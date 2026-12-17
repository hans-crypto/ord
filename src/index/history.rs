//! Inscription history, recorded with `--index-inscription-history`.
//!
//! ord's other tables hold where an inscription is now: a spent output's
//! entry is deleted. This module keeps one row per move instead, written by
//! the inscription updater into the same write transaction as the location
//! it describes. A crash therefore loses a row only together with the block
//! that produced it, and a reorg removes it through the same savepoint
//! restore that removes the block.
//!
//! Rows are keyed by `(height, index within the block)`. Three tables point
//! at them: by sequence number, by transaction id and by script pubkey. Each
//! is keyed by `(subject, n)`, where `n` counts that subject's rows from 0, so
//! a page is a range read at a computed position, as `/inscriptions/{page}`
//! reads sequence numbers: every page costs the same, however deep.
//! Script pubkeys are stored raw, so outputs without an address (`OP_RETURN`,
//! non-standard scripts) are kept as well.
//!
//! A row holds only where the inscription went. Where it came from is the
//! inscription's previous row: history starts with the index (see
//! `Index::open`), so that row always exists.

use {
  super::*,
  redb::{ReadTransaction, StorageError},
};

/// `(height, index of the move within the block)`
pub(crate) type HistoryKey = (u32, u32);

pub(crate) type HistoryEntryValue = (
  u8,            // flags
  SatPointValue, // new satpoint
  Vec<u8>,       // new script pubkey
  u32,           // sequence number
  TxidValue,     // txid
  u64,           // value of the output holding the inscription
);

#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum HistoryFlag {
  Burned = 0,
  Created = 1,
  Fee = 2,
  Lost = 3,
  Unbound = 4,
}

impl HistoryFlag {
  fn flag(self) -> u8 {
    1 << self as u8
  }

  pub(crate) fn set(self, flags: &mut u8) {
    *flags |= self.flag();
  }

  pub(crate) fn is_set(self, flags: u8) -> bool {
    flags & self.flag() != 0
  }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HistoryEntry {
  pub(crate) flags: u8,
  pub(crate) new_satpoint: SatPoint,
  /// Empty when the inscription is lost or unbound, see `has_output`.
  pub(crate) new_script_pubkey: Vec<u8>,
  pub(crate) sequence_number: u32,
  pub(crate) txid: Txid,
  /// Zero when the inscription is lost or unbound.
  pub(crate) value: u64,
}

impl HistoryEntry {
  /// Whether `new_satpoint` is in a transaction output. Lost and unbound
  /// inscriptions sit on special outpoints that belong to no transaction.
  fn has_output(&self) -> bool {
    !HistoryFlag::Lost.is_set(self.flags) && !HistoryFlag::Unbound.is_set(self.flags)
  }
}

impl Entry for HistoryEntry {
  type Value = HistoryEntryValue;

  #[rustfmt::skip]
  fn load(
    (
      flags,
      new_satpoint,
      new_script_pubkey,
      sequence_number,
      txid,
      value,
    ): HistoryEntryValue,
  ) -> Self {
    Self {
      flags,
      new_satpoint: SatPoint::load(new_satpoint),
      new_script_pubkey,
      sequence_number,
      txid: Txid::load(txid),
      value,
    }
  }

  fn store(self) -> Self::Value {
    (
      self.flags,
      self.new_satpoint.store(),
      self.new_script_pubkey,
      self.sequence_number,
      self.txid.store(),
      self.value,
    )
  }
}

/// Appends `value` to `subject`'s rows in `table` under the next `n`.
macro_rules! append {
  ($table:expr, $subject:expr, $value:expr) => {{
    let n = $table
      .range(($subject, 0)..=($subject, u32::MAX))?
      .next_back()
      .transpose()?
      .map_or(0, |(key, _)| key.value().1 + 1);
    $table.insert(($subject, n), $value)?;
  }};
}

/// Reads one page of `subject`'s rows from `table`, plus one row, so
/// `load_moves` can tell whether there is a next page.
macro_rules! page {
  ($table:expr, $subject:expr, $page_size:expr, $page_index:expr) => {{
    match u32::try_from($page_index.saturating_mul($page_size)) {
      Ok(start) => $table
        .range(($subject, start)..=($subject, u32::MAX))?
        .take($page_size.saturating_add(1))
        .map(|result| result.map(|(_, key)| key.value()))
        .collect::<Result<Vec<HistoryKey>, StorageError>>()?,
      Err(_) => Vec::new(),
    }
  }};
}

/// Writes history rows for one block into the index's write transaction.
pub(super) struct HistoryWriter<'tx> {
  entries: Table<'tx, HistoryKey, HistoryEntryValue>,
  height: u32,
  next_index: u32,
  script_pubkey_to_history: Table<'tx, (&'static [u8], u32), HistoryKey>,
  sequence_number_to_history: Table<'tx, (u32, u32), HistoryKey>,
  transaction_id_to_history: Table<'tx, (&'static TxidValue, u32), HistoryKey>,
}

impl<'tx> HistoryWriter<'tx> {
  pub(super) fn new(wtx: &'tx WriteTransaction, height: u32) -> Result<Self> {
    Ok(Self {
      entries: wtx.open_table(HISTORY_KEY_TO_HISTORY_ENTRY)?,
      height,
      next_index: 0,
      script_pubkey_to_history: wtx.open_table(SCRIPT_PUBKEY_TO_HISTORY)?,
      sequence_number_to_history: wtx.open_table(SEQUENCE_NUMBER_TO_HISTORY)?,
      transaction_id_to_history: wtx.open_table(TRANSACTION_ID_TO_HISTORY)?,
    })
  }

  pub(super) fn record(&mut self, entry: HistoryEntry) -> Result {
    let key = (self.height, self.next_index);
    self.next_index += 1;

    append!(self.sequence_number_to_history, entry.sequence_number, key);

    append!(self.transaction_id_to_history, &entry.txid.store(), key);

    // A move to fees also belongs to the coinbase that received it.
    if entry.has_output() && entry.new_satpoint.outpoint.txid != entry.txid {
      append!(
        self.transaction_id_to_history,
        &entry.new_satpoint.outpoint.txid.store(),
        key
      );
    }

    if entry.has_output() {
      append!(
        self.script_pubkey_to_history,
        entry.new_script_pubkey.as_slice(),
        key
      );
    }

    self.entries.insert(key, entry.store())?;

    Ok(())
  }
}

impl Index {
  pub(crate) fn get_inscription_history_paginated(
    &self,
    inscription_id: InscriptionId,
    page_size: usize,
    page_index: usize,
  ) -> Result<Option<(Vec<api::InscriptionMove>, bool)>> {
    let rtx = self.database.begin_read()?;

    let Some(sequence_number) = rtx
      .open_table(INSCRIPTION_ID_TO_SEQUENCE_NUMBER)?
      .get(&inscription_id.store())?
      .map(|guard| guard.value())
    else {
      return Ok(None);
    };

    let keys = page!(
      rtx.open_table(SEQUENCE_NUMBER_TO_HISTORY)?,
      sequence_number,
      page_size,
      page_index
    );

    self.load_moves(&rtx, keys, page_size).map(Some)
  }

  pub(crate) fn get_transaction_history_paginated(
    &self,
    txid: Txid,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let rtx = self.database.begin_read()?;

    let keys = page!(
      rtx.open_table(TRANSACTION_ID_TO_HISTORY)?,
      &txid.store(),
      page_size,
      page_index
    );

    self.load_moves(&rtx, keys, page_size)
  }

  pub(crate) fn get_script_pubkey_history_paginated(
    &self,
    script_pubkey: &Script,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let rtx = self.database.begin_read()?;

    let keys = page!(
      rtx.open_table(SCRIPT_PUBKEY_TO_HISTORY)?,
      script_pubkey.as_bytes(),
      page_size,
      page_index
    );

    self.load_moves(&rtx, keys, page_size)
  }

  /// Rolls the index back to its oldest savepoint, the deepest state ord
  /// returns to after a reorg. A history backfill is written at that height,
  /// so the savepoint taken after it lies as deep as the one it replaces, and
  /// a reorg never restores a state that holds an orphaned block. Returns
  /// whether the index had a savepoint.
  pub(crate) fn restore_oldest_savepoint(&self) -> Result<bool> {
    let mut wtx = self.begin_write()?;

    let Some(oldest) = wtx.list_persistent_savepoints()?.min() else {
      return Ok(false);
    };

    let savepoint = wtx.get_persistent_savepoint(oldest)?;
    wtx.restore_savepoint(&savepoint)?;
    wtx.commit()?;

    Ok(true)
  }

  /// Copies the history that `scratch` recorded into this index, which was
  /// built without it, and turns recording on. `scratch` indexed the same
  /// blocks with only inscriptions and their history, so before anything is
  /// written every inscription must have the same id, number, height and
  /// location in both. A lost inscription's offset counts the sats lost since
  /// the index's first block, which is earlier with `--index-sats` or
  /// `--index-addresses`, so lost locations differ by the sats this index lost
  /// before `scratch` began, and the copied rows are shifted by that.
  ///
  /// Restoring a savepoint taken before the backfill would delete the
  /// history, so those savepoints are replaced by one taken after it. Call
  /// `restore_oldest_savepoint` first, so that one lies as deep.
  ///
  /// Returns the number of inscriptions and of history rows.
  pub(crate) fn backfill_history(&self, scratch: &Index) -> Result<(u64, u64)> {
    ensure!(
      self.index_inscriptions,
      "index at `{}` does not index inscriptions",
      self.path.display()
    );

    ensure!(
      !self.index_inscription_history,
      "index at `{}` already records inscription history",
      self.path.display()
    );

    ensure!(
      scratch.index_inscriptions && scratch.index_inscription_history,
      "`{}` is not a history backfill",
      scratch.path.display()
    );

    let height = self.block_height()?;

    ensure!(
      height == scratch.block_height()?
        && self.block_hash(height.map(|height| height.n()))?
          == scratch.block_hash(height.map(|height| height.n()))?,
      "history backfill at `{}` is not at the index's block",
      scratch.path.display()
    );

    let lost_sats = |index: &Index| -> Result<i128> {
      Ok(i128::from(
        index
          .database
          .begin_read()?
          .open_table(STATISTIC_TO_COUNT)?
          .get(&Statistic::LostSats.key())?
          .map(|lost_sats| lost_sats.value())
          .unwrap_or_default(),
      ))
    };

    let lost_sats_before_scratch = lost_sats(self)? - lost_sats(scratch)?;

    let shift = |satpoint: SatPoint| -> Result<SatPoint> {
      if satpoint.outpoint != OutPoint::null() {
        return Ok(satpoint);
      }

      Ok(SatPoint {
        offset: u64::try_from(i128::from(satpoint.offset) + lost_sats_before_scratch)?,
        ..satpoint
      })
    };

    let rtx = scratch.database.begin_read()?;
    let mut wtx = self.begin_write()?;

    let inscriptions = {
      let ours = wtx.open_table(SEQUENCE_NUMBER_TO_INSCRIPTION_ENTRY)?;
      let theirs = rtx.open_table(SEQUENCE_NUMBER_TO_INSCRIPTION_ENTRY)?;
      let our_satpoints = wtx.open_table(SEQUENCE_NUMBER_TO_SATPOINT)?;
      let their_satpoints = rtx.open_table(SEQUENCE_NUMBER_TO_SATPOINT)?;

      ensure!(
        ours.len()? == theirs.len()?,
        "index has {} inscriptions, history backfill has {}",
        ours.len()?,
        theirs.len()?
      );

      for (our, their) in ours.iter()?.zip(theirs.iter()?) {
        let (sequence_number, our) = our?;
        let (their_sequence_number, their) = their?;
        let sequence_number = sequence_number.value();
        let our = InscriptionEntry::load(our.value());
        let their = InscriptionEntry::load(their.value());

        ensure!(
          sequence_number == their_sequence_number.value()
            && our.id == their.id
            && our.inscription_number == their.inscription_number
            && our.height == their.height,
          "inscription with sequence number {sequence_number} is {} in the index and {} in the history backfill",
          our.id,
          their.id,
        );

        let our_satpoint = our_satpoints
          .get(sequence_number)?
          .map(|satpoint| SatPoint::load(*satpoint.value()));

        let their_satpoint = their_satpoints
          .get(sequence_number)?
          .map(|satpoint| shift(SatPoint::load(*satpoint.value())))
          .transpose()?;

        ensure!(
          our_satpoint == their_satpoint,
          "inscription {} is at {our_satpoint:?} in the index and at {their_satpoint:?} in the history backfill",
          our.id,
        );
      }

      ours.len()?
    };

    let moves = {
      let mut entries = wtx.open_table(HISTORY_KEY_TO_HISTORY_ENTRY)?;

      for row in rtx.open_table(HISTORY_KEY_TO_HISTORY_ENTRY)?.iter()? {
        let (key, value) = row?;
        let mut entry = HistoryEntry::load(value.value());
        entry.new_satpoint = shift(entry.new_satpoint)?;
        entries.insert(key.value(), entry.store())?;
      }

      entries.len()?
    };

    macro_rules! copy {
      ($table:expr) => {{
        let mut ours = wtx.open_table($table)?;
        for row in rtx.open_table($table)?.iter()? {
          let (key, value) = row?;
          ours.insert(key.value(), value.value())?;
        }
      }};
    }

    copy!(SCRIPT_PUBKEY_TO_HISTORY);
    copy!(SEQUENCE_NUMBER_TO_HISTORY);
    copy!(TRANSACTION_ID_TO_HISTORY);

    let savepoints = wtx.list_persistent_savepoints()?.collect::<Vec<u64>>();

    for savepoint in savepoints {
      wtx.delete_persistent_savepoint(savepoint)?;
    }

    {
      let mut statistics = wtx.open_table(STATISTIC_TO_COUNT)?;
      Self::set_statistic(&mut statistics, Statistic::IndexInscriptionHistory, 1)?;
      Self::set_statistic(
        &mut statistics,
        Statistic::LastSavepointHeight,
        height
          .map(|height| u64::from(height.n()))
          .unwrap_or_default(),
      )?;
    }

    wtx.set_quick_repair(true);
    wtx.commit()?;

    if !matches!(self.durability, redb::Durability::None) {
      let wtx = self.begin_write()?;
      wtx.persistent_savepoint()?;
      wtx.commit()?;
    }

    Ok((inscriptions, moves))
  }

  fn load_moves(
    &self,
    rtx: &ReadTransaction,
    mut keys: Vec<HistoryKey>,
    page_size: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let more = keys.len() > page_size;

    if more {
      keys.pop();
    }

    let entries = rtx.open_table(HISTORY_KEY_TO_HISTORY_ENTRY)?;
    let sequence_number_to_entry = rtx.open_table(SEQUENCE_NUMBER_TO_INSCRIPTION_ENTRY)?;
    let chain = self.settings.chain();

    let script = |script_pubkey: Vec<u8>| {
      let script_pubkey = ScriptBuf::from_bytes(script_pubkey);
      let address = chain
        .address_from_script(&script_pubkey)
        .ok()
        .map(|address| uncheck(&address));
      (Some(script_pubkey), address)
    };

    let mut moves = Vec::with_capacity(keys.len());

    for (height, index) in keys {
      let entry = HistoryEntry::load(
        entries
          .get((height, index))?
          .ok_or_else(|| anyhow!("history entry ({height}, {index}) not found"))?
          .value(),
      );

      let inscription = InscriptionEntry::load(
        sequence_number_to_entry
          .get(entry.sequence_number)?
          .ok_or_else(|| anyhow!("inscription {} not found", entry.sequence_number))?
          .value(),
      );

      let has_output = entry.has_output();

      let (new_script_pubkey, new_address) = if has_output {
        script(entry.new_script_pubkey)
      } else {
        (None, None)
      };

      moves.push(api::InscriptionMove {
        burned: HistoryFlag::Burned.is_set(entry.flags),
        created: HistoryFlag::Created.is_set(entry.flags),
        fee: HistoryFlag::Fee.is_set(entry.flags),
        height,
        index,
        inscription_id: inscription.id,
        inscription_number: inscription.inscription_number,
        lost: HistoryFlag::Lost.is_set(entry.flags),
        new_address,
        new_satpoint: entry.new_satpoint,
        new_script_pubkey,
        sequence_number: entry.sequence_number,
        txid: entry.txid,
        unbound: HistoryFlag::Unbound.is_set(entry.flags),
        value: has_output.then_some(entry.value),
      });
    }

    Ok((moves, more))
  }
}

#[cfg(test)]
pub(super) mod tests {
  use {super::*, crate::index::testing::Context};

  pub(crate) fn configurations() -> Vec<Context> {
    vec![
      Context::builder()
        .arg("--index-inscription-history")
        .build(),
      Context::builder()
        .args([
          "--index-addresses",
          "--index-inscription-history",
          "--index-sats",
        ])
        .build(),
    ]
  }

  pub(crate) fn regtest_address(script_pubkey: &Script) -> Option<Address<NetworkUnchecked>> {
    Chain::Regtest
      .address_from_script(script_pubkey)
      .ok()
      .map(|address| uncheck(&address))
  }

  /// The expected move into a normal output, before any flag is set.
  pub(crate) fn expected(
    context: &Context,
    (height, index): HistoryKey,
    txid: Txid,
    inscription_id: InscriptionId,
    created: bool,
    new_satpoint: SatPoint,
  ) -> api::InscriptionMove {
    let entry = context
      .index
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    let txout = context
      .index
      .get_transaction(new_satpoint.outpoint.txid)
      .unwrap()
      .unwrap()
      .output
      .into_iter()
      .nth(new_satpoint.outpoint.vout.try_into().unwrap())
      .unwrap();

    api::InscriptionMove {
      burned: false,
      created,
      fee: false,
      height,
      index,
      inscription_id,
      inscription_number: entry.inscription_number,
      lost: false,
      new_address: regtest_address(&txout.script_pubkey),
      new_satpoint,
      new_script_pubkey: Some(txout.script_pubkey),
      sequence_number: entry.sequence_number,
      txid,
      unbound: false,
      value: Some(txout.value.to_sat()),
    }
  }

  pub(crate) fn inscription_history(
    context: &Context,
    id: InscriptionId,
  ) -> Vec<api::InscriptionMove> {
    let (moves, more) = context
      .index
      .get_inscription_history_paginated(id, 100, 0)
      .unwrap()
      .unwrap();
    assert!(!more);
    moves
  }

  pub(crate) fn transaction_history(context: &Context, txid: Txid) -> Vec<api::InscriptionMove> {
    let (moves, more) = context
      .index
      .get_transaction_history_paginated(txid, 100, 0)
      .unwrap();
    assert!(!more);
    moves
  }

  pub(crate) fn address_history(context: &Context, address: &Address) -> Vec<api::InscriptionMove> {
    let (moves, more) = context
      .index
      .get_script_pubkey_history_paginated(&address.script_pubkey(), 100, 0)
      .unwrap();
    assert!(!more);
    moves
  }

  #[test]
  fn creation_and_transfer_are_recorded() {
    for context in configurations() {
      context.mine_blocks(1);

      let create_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        recipient: Some(address(0)),
        ..default()
      });
      context.mine_blocks(1);
      let id = InscriptionId {
        txid: create_txid,
        index: 0,
      };

      let transfer_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, Default::default())],
        recipient: Some(address(1)),
        ..default()
      });
      context.mine_blocks(1);

      let created_at = SatPoint {
        outpoint: OutPoint::new(create_txid, 0),
        offset: 0,
      };
      let transferred_to = SatPoint {
        outpoint: OutPoint::new(transfer_txid, 0),
        offset: 0,
      };

      let creation = expected(&context, (2, 0), create_txid, id, true, created_at);
      let transfer = expected(&context, (3, 0), transfer_txid, id, false, transferred_to);

      assert_eq!(creation.new_script_pubkey, Some(address(0).script_pubkey()));
      assert_eq!(transfer.new_script_pubkey, Some(address(1).script_pubkey()));

      pretty_assert_eq!(
        inscription_history(&context, id),
        [creation.clone(), transfer.clone()]
      );
      pretty_assert_eq!(
        transaction_history(&context, create_txid),
        vec![creation.clone()]
      );
      pretty_assert_eq!(
        transaction_history(&context, transfer_txid),
        vec![transfer.clone()]
      );
      pretty_assert_eq!(address_history(&context, &address(0)), [creation]);
      pretty_assert_eq!(address_history(&context, &address(1)), [transfer]);
    }
  }

  #[test]
  fn moves_in_one_block_get_consecutive_indices() {
    for context in configurations() {
      context.mine_blocks(2);

      let first = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "a").to_witness())],
        ..default()
      });
      let second = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 0, 0, inscription("text/plain", "b").to_witness())],
        ..default()
      });
      context.mine_blocks(1);

      assert_eq!(
        [first, second].map(|txid| {
          let moves = transaction_history(&context, txid);
          assert_eq!(moves.len(), 1);
          (moves[0].height, moves[0].index)
        }),
        [(3, 0), (3, 1)]
      );
    }
  }

  #[test]
  fn transfer_to_fees_names_the_paying_transaction_and_the_coinbase() {
    for context in configurations() {
      context.mine_blocks(1);

      let create_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        recipient: Some(address(0)),
        ..default()
      });
      context.mine_blocks(1);
      let id = InscriptionId {
        txid: create_txid,
        index: 0,
      };

      let fee_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, Default::default())],
        fee: 50 * COIN_VALUE,
        outputs: 0,
        ..default()
      });
      let coinbase_txid = context.mine_blocks(1)[0].txdata[0].compute_txid();

      let mut to_fees = expected(
        &context,
        (3, 0),
        fee_txid,
        id,
        false,
        SatPoint {
          outpoint: OutPoint::new(coinbase_txid, 0),
          offset: 50 * COIN_VALUE,
        },
      );
      to_fees.fee = true;

      pretty_assert_eq!(inscription_history(&context, id)[1], to_fees);
      pretty_assert_eq!(transaction_history(&context, fee_txid), [to_fees.clone()]);
      pretty_assert_eq!(transaction_history(&context, coinbase_txid), [to_fees]);
    }
  }

  #[test]
  fn creation_into_fees_is_marked_created_and_fee() {
    for context in configurations() {
      context.mine_blocks(1);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        fee: 50 * COIN_VALUE,
        ..default()
      });
      let coinbase_txid = context.mine_blocks(1)[0].txdata[0].compute_txid();
      let id = InscriptionId { txid, index: 0 };

      let mut creation = expected(
        &context,
        (2, 0),
        txid,
        id,
        true,
        SatPoint {
          outpoint: OutPoint::new(coinbase_txid, 0),
          offset: 50 * COIN_VALUE,
        },
      );
      creation.fee = true;

      pretty_assert_eq!(inscription_history(&context, id), [creation.clone()]);
      pretty_assert_eq!(transaction_history(&context, txid), [creation.clone()]);
      pretty_assert_eq!(transaction_history(&context, coinbase_txid), [creation]);
    }
  }

  #[test]
  fn inscription_lost_to_a_coinbase_without_room_is_marked_lost() {
    for context in configurations() {
      context.mine_blocks(1);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        fee: 50 * COIN_VALUE,
        ..default()
      });
      let coinbase_txid = context.mine_blocks_with_subsidy(1, 0)[0].txdata[0].compute_txid();
      let id = InscriptionId { txid, index: 0 };

      let entry = context.index.get_inscription_entry(id).unwrap().unwrap();

      let moves = inscription_history(&context, id);

      pretty_assert_eq!(
        moves,
        [api::InscriptionMove {
          burned: false,
          created: true,
          fee: true,
          height: 2,
          index: 0,
          inscription_id: id,
          inscription_number: entry.inscription_number,
          lost: true,
          new_address: None,
          new_satpoint: SatPoint {
            outpoint: OutPoint::null(),
            offset: 0,
          },
          new_script_pubkey: None,
          sequence_number: entry.sequence_number,
          txid,
          unbound: false,
          value: None,
        }]
      );

      pretty_assert_eq!(transaction_history(&context, txid), moves);
      assert!(transaction_history(&context, coinbase_txid).is_empty());
    }
  }

  #[test]
  fn transfer_to_op_return_is_marked_burned() {
    for context in configurations() {
      context.mine_blocks(1);

      let create_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        recipient: Some(address(0)),
        ..default()
      });
      context.mine_blocks(1);
      let id = InscriptionId {
        txid: create_txid,
        index: 0,
      };

      let op_return = script::Builder::new()
        .push_opcode(opcodes::all::OP_RETURN)
        .into_script();

      let burn_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, Default::default())],
        outputs: 0,
        op_return_index: Some(0),
        op_return_value: Some(50 * COIN_VALUE),
        op_return: Some(op_return.clone()),
        ..default()
      });
      context.mine_blocks(1);

      let mut burn = expected(
        &context,
        (3, 0),
        burn_txid,
        id,
        false,
        SatPoint {
          outpoint: OutPoint::new(burn_txid, 0),
          offset: 0,
        },
      );
      burn.burned = true;

      assert_eq!(burn.new_script_pubkey, Some(op_return.clone()));
      assert_eq!(burn.new_address, None);

      pretty_assert_eq!(inscription_history(&context, id)[1], burn);

      let (moves, _) = context
        .index
        .get_script_pubkey_history_paginated(&op_return, 100, 0)
        .unwrap();
      pretty_assert_eq!(moves, [burn]);
    }
  }

  #[test]
  fn inscription_without_sats_is_marked_unbound() {
    for context in configurations() {
      context.mine_blocks(1);

      context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, Default::default())],
        fee: 50 * COIN_VALUE,
        ..default()
      });
      context.mine_blocks(1);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, inscription("text/plain", "hello").to_witness())],
        ..default()
      });
      context.mine_blocks(1);
      let id = InscriptionId { txid, index: 0 };

      let entry = context.index.get_inscription_entry(id).unwrap().unwrap();

      pretty_assert_eq!(
        inscription_history(&context, id),
        [api::InscriptionMove {
          burned: false,
          created: true,
          fee: false,
          height: 3,
          index: 0,
          inscription_id: id,
          inscription_number: entry.inscription_number,
          lost: false,
          new_address: None,
          new_satpoint: SatPoint {
            outpoint: unbound_outpoint(),
            offset: 0,
          },
          new_script_pubkey: None,
          sequence_number: entry.sequence_number,
          txid,
          unbound: true,
          value: None,
        }]
      );
    }
  }

  #[test]
  fn reorg_removes_the_history_of_the_orphaned_block() {
    for mut context in configurations() {
      context.index.set_durability(redb::Durability::Immediate);

      context.mine_blocks(1);

      let create_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        recipient: Some(address(0)),
        ..default()
      });
      context.mine_blocks(6);
      let id = InscriptionId {
        txid: create_txid,
        index: 0,
      };

      let transfer_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, Default::default())],
        recipient: Some(address(1)),
        ..default()
      });
      context.mine_blocks(1);

      assert_eq!(inscription_history(&context, id).len(), 2);

      context.core.invalidate_tip();
      context.mine_blocks(2);

      let created_at = SatPoint {
        outpoint: OutPoint::new(create_txid, 0),
        offset: 0,
      };

      pretty_assert_eq!(
        inscription_history(&context, id),
        [expected(
          &context,
          (2, 0),
          create_txid,
          id,
          true,
          created_at
        )]
      );
      assert!(transaction_history(&context, transfer_txid).is_empty());
      assert!(address_history(&context, &address(1)).is_empty());
    }
  }

  #[test]
  fn history_does_not_need_the_address_index() {
    let context = Context::builder()
      .arg("--index-inscription-history")
      .build();

    assert!(!context.index.has_address_index());
    assert!(context.index.has_inscription_history_index());
  }

  /// A row names only the new location. The previous owner of a transfer is
  /// the location in the row before it.
  #[test]
  fn each_row_names_only_the_new_location() {
    for context in configurations() {
      context.mine_blocks(1);

      let create_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        recipient: Some(address(0)),
        ..default()
      });
      context.mine_blocks(1);
      let id = InscriptionId {
        txid: create_txid,
        index: 0,
      };

      let first_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, Default::default())],
        recipient: Some(address(1)),
        ..default()
      });
      context.mine_blocks(1);

      let second_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(3, 1, 0, Default::default())],
        recipient: Some(address(2)),
        ..default()
      });
      context.mine_blocks(1);

      let at = |txid| SatPoint {
        outpoint: OutPoint::new(txid, 0),
        offset: 0,
      };

      let creation = expected(&context, (2, 0), create_txid, id, true, at(create_txid));
      let first = expected(&context, (3, 0), first_txid, id, false, at(first_txid));
      let second = expected(&context, (4, 0), second_txid, id, false, at(second_txid));

      pretty_assert_eq!(
        inscription_history(&context, id),
        [creation.clone(), first.clone(), second.clone()]
      );
      pretty_assert_eq!(address_history(&context, &address(0)), [creation]);
      pretty_assert_eq!(address_history(&context, &address(1)), [first]);
      pretty_assert_eq!(address_history(&context, &address(2)), [second]);
    }
  }

  /// Five inscriptions created to `address(0)`, in five blocks.
  fn five_creations_to_one_address(context: &Context) -> Vec<Txid> {
    context.mine_blocks(5);

    (1..=5)
      .map(|block| {
        let txid = context.core.broadcast_tx(TransactionTemplate {
          inputs: &[(block, 0, 0, inscription("text/plain", "hello").to_witness())],
          recipient: Some(address(0)),
          ..default()
        });
        context.mine_blocks(1);
        txid
      })
      .collect()
  }

  fn page(context: &Context, page_index: usize) -> (Vec<Txid>, bool) {
    let (moves, more) = context
      .index
      .get_script_pubkey_history_paginated(&address(0).script_pubkey(), 2, page_index)
      .unwrap();
    (moves.into_iter().map(|m| m.txid).collect(), more)
  }

  #[test]
  fn pages_split_a_subjects_rows_in_order() {
    for context in configurations() {
      let txids = five_creations_to_one_address(&context);

      assert_eq!(page(&context, 0), (txids[0..2].to_vec(), true));
      assert_eq!(page(&context, 1), (txids[2..4].to_vec(), true));
      assert_eq!(page(&context, 2), (txids[4..5].to_vec(), false));
      assert_eq!(page(&context, 3), (Vec::new(), false));
      assert_eq!(page(&context, usize::MAX), (Vec::new(), false));
    }
  }

  /// A page is read at its position, not by counting the rows before it: with
  /// the first four rows of `address(0)` gone, page 2 still holds row 4, where
  /// counting would skip the remaining rows and find nothing.
  #[test]
  fn a_page_is_read_at_its_position() {
    let context = Context::builder()
      .arg("--index-inscription-history")
      .build();
    let txids = five_creations_to_one_address(&context);

    let wtx = context.index.begin_write().unwrap();
    {
      let mut table = wtx.open_table(SCRIPT_PUBKEY_TO_HISTORY).unwrap();
      let script_pubkey = address(0).script_pubkey();
      for n in 0..4 {
        table
          .remove((script_pubkey.as_bytes(), n))
          .unwrap()
          .unwrap();
      }
    }
    wtx.commit().unwrap();

    assert_eq!(page(&context, 2), (txids[4..5].to_vec(), false));
  }

  /// Mines a creation, a transfer, a move to fees, a lost creation, a burn
  /// and an unbound creation. Returns the lost inscription.
  fn mine_every_kind_of_move(context: &Context) -> InscriptionId {
    context.mine_blocks(5);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "a").to_witness())],
      recipient: Some(address(0)),
      ..default()
    });
    context.mine_blocks(1);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(6, 1, 0, Default::default())],
      recipient: Some(address(1)),
      ..default()
    });
    context.mine_blocks(1);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(7, 1, 0, Default::default())],
      fee: 50 * COIN_VALUE,
      outputs: 0,
      ..default()
    });
    context.mine_blocks(1);

    let lost = context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/plain", "b").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    context.mine_blocks_with_subsidy(1, 0);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 0, 0, inscription("text/plain", "c").to_witness())],
      recipient: Some(address(0)),
      ..default()
    });
    context.mine_blocks(1);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(10, 1, 0, Default::default())],
      outputs: 0,
      op_return_index: Some(0),
      op_return_value: Some(50 * COIN_VALUE),
      op_return: Some(
        script::Builder::new()
          .push_opcode(opcodes::all::OP_RETURN)
          .into_script(),
      ),
      ..default()
    });
    context.mine_blocks(1);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(4, 0, 0, Default::default())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    context.mine_blocks(1);

    context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(12, 1, 0, inscription("text/plain", "d").to_witness())],
      ..default()
    });
    context.mine_blocks(1);

    InscriptionId {
      txid: lost,
      index: 0,
    }
  }

  fn scratch(context: &Context, height_limit: Option<u32>) -> Index {
    let scratch = Index::open(
      &context
        .index
        .settings
        .for_history_backfill(context.tempdir.path().join("scratch.redb"), height_limit),
    )
    .unwrap();
    scratch.update().unwrap();
    scratch
  }

  fn backfill(context: &Context) -> Result<(u64, u64)> {
    context.index.restore_oldest_savepoint().unwrap();
    let height = context.index.block_height().unwrap().unwrap().n();
    context
      .index
      .backfill_history(&scratch(context, Some(height + 1)))
  }

  /// An index of the same blocks that recorded history while indexing.
  fn reference(context: &Context) -> Index {
    let reference = Index::open(
      &context
        .index
        .settings
        .with_inscription_history_at(context.tempdir.path().join("reference.redb")),
    )
    .unwrap();
    reference.update().unwrap();
    reference
  }

  fn history_tables(index: &Index) -> Vec<String> {
    let rtx = index.database.begin_read().unwrap();
    let mut rows = Vec::new();

    macro_rules! dump {
      ($table:expr) => {
        match rtx.open_table($table) {
          Err(redb::TableError::TableDoesNotExist(_)) => {}
          table => {
            for row in table.unwrap().iter().unwrap() {
              let (key, value) = row.unwrap();
              rows.push(format!(
                "{} {:?} {:?}",
                stringify!($table),
                key.value(),
                value.value()
              ));
            }
          }
        }
      };
    }

    dump!(HISTORY_KEY_TO_HISTORY_ENTRY);
    dump!(SCRIPT_PUBKEY_TO_HISTORY);
    dump!(SEQUENCE_NUMBER_TO_HISTORY);
    dump!(TRANSACTION_ID_TO_HISTORY);

    rows
  }

  fn add_to_lost_location(context: &Context, lost: InscriptionId, sats: u64) {
    let wtx = context.index.begin_write().unwrap();
    {
      let sequence_number = wtx
        .open_table(INSCRIPTION_ID_TO_SEQUENCE_NUMBER)
        .unwrap()
        .get(&lost.store())
        .unwrap()
        .unwrap()
        .value();
      let mut satpoints = wtx.open_table(SEQUENCE_NUMBER_TO_SATPOINT).unwrap();
      let mut satpoint = SatPoint::load(*satpoints.get(sequence_number).unwrap().unwrap().value());
      satpoint.offset += sats;
      satpoints
        .insert(sequence_number, &satpoint.store())
        .unwrap();
    }
    wtx.commit().unwrap();
  }

  #[test]
  fn backfill_records_the_history_an_index_built_with_it_records() {
    for args in [
      vec![],
      vec!["--index-sats"],
      vec!["--index-addresses", "--index-sats"],
    ] {
      let context = Context::builder().args(args).build();
      mine_every_kind_of_move(&context);

      let reference = reference(&context);
      let expected = history_tables(&reference);
      assert!(expected.len() > 6, "{expected:#?}");

      assert_eq!(history_tables(&context.index), Vec::<String>::new());

      let (inscriptions, moves) = backfill(&context).unwrap();
      assert_eq!(inscriptions, 4);
      assert_eq!(
        moves,
        reference
          .database
          .begin_read()
          .unwrap()
          .open_table(HISTORY_KEY_TO_HISTORY_ENTRY)
          .unwrap()
          .len()
          .unwrap()
      );

      pretty_assert_eq!(history_tables(&context.index), expected);
      assert_eq!(
        context.index.statistic(Statistic::IndexInscriptionHistory),
        1
      );
    }
  }

  /// With `--index-sats` the index counts lost sats from block 0, and a
  /// history backfill only from the first inscription height. Such an index
  /// is simulated by adding the same lost sats to its count and to its lost
  /// inscription's location.
  #[test]
  fn backfill_shifts_lost_locations_by_the_sats_lost_before_it_began() {
    let context = Context::builder().arg("--index-sats").build();
    let lost = mine_every_kind_of_move(&context);
    let lost_before = 7 * COIN_VALUE;

    let reference_offset = {
      let reference = reference(&context);
      let (moves, _) = reference
        .get_inscription_history_paginated(lost, 100, 0)
        .unwrap()
        .unwrap();
      assert_eq!(moves[0].new_satpoint.outpoint, OutPoint::null());
      moves[0].new_satpoint.offset
    };

    add_to_lost_location(&context, lost, lost_before);

    let wtx = context.index.begin_write().unwrap();
    {
      let mut statistics = wtx.open_table(STATISTIC_TO_COUNT).unwrap();
      let lost_sats = statistics
        .get(&Statistic::LostSats.key())
        .unwrap()
        .unwrap()
        .value();
      Index::set_statistic(
        &mut statistics,
        Statistic::LostSats,
        lost_sats + lost_before,
      )
      .unwrap();
    }
    wtx.commit().unwrap();

    backfill(&context).unwrap();

    let (moves, _) = context
      .index
      .get_inscription_history_paginated(lost, 100, 0)
      .unwrap()
      .unwrap();
    assert_eq!(
      moves[0].new_satpoint,
      SatPoint {
        outpoint: OutPoint::null(),
        offset: reference_offset + lost_before,
      }
    );
  }

  #[test]
  fn backfill_refuses_an_inscription_at_another_location() {
    let context = Context::builder().build();
    let lost = mine_every_kind_of_move(&context);

    add_to_lost_location(&context, lost, 1);

    let error = backfill(&context).unwrap_err().to_string();
    assert!(
      error.starts_with(&format!("inscription {lost} is at Some(")),
      "{error}"
    );
    assert_eq!(history_tables(&context.index), Vec::<String>::new());
    assert_eq!(
      context.index.statistic(Statistic::IndexInscriptionHistory),
      0
    );
  }

  #[test]
  fn backfill_refuses_a_scratch_at_another_height() {
    let context = Context::builder().build();
    mine_every_kind_of_move(&context);
    let height = context.index.block_height().unwrap().unwrap().n();

    assert_eq!(
      context
        .index
        .backfill_history(&scratch(&context, Some(height)))
        .unwrap_err()
        .to_string(),
      format!(
        "history backfill at `{}` is not at the index's block",
        context.tempdir.path().join("scratch.redb").display()
      )
    );
  }

  #[test]
  fn backfill_refuses_an_index_that_already_records_history() {
    let context = Context::builder()
      .arg("--index-inscription-history")
      .build();
    mine_every_kind_of_move(&context);

    assert_eq!(
      backfill(&context).unwrap_err().to_string(),
      format!(
        "index at `{}` already records inscription history",
        context.index.path.display()
      )
    );
  }

  /// The backfill first rolls the index back to its oldest savepoint, so the
  /// savepoint taken after it lies below the tip the index had reached. A
  /// reorg of that tip then restores a state without the orphaned block, and
  /// the history ends up as if it had been recorded from the start.
  #[test]
  fn a_reorg_of_the_tip_the_index_had_reached_rolls_back_cleanly() {
    let mut context = Context::builder().build();
    context.index.set_durability(redb::Durability::Immediate);
    mine_every_kind_of_move(&context);
    let tip = context.index.block_height().unwrap().unwrap();

    backfill(&context).unwrap();
    assert!(context.index.block_height().unwrap().unwrap() < tip);

    let settings = context
      .index
      .settings
      .with_inscription_history_at(context.index.path.clone());
    let Context {
      index,
      core,
      tempdir,
    } = context;
    drop(index);
    let mut index = Index::open(&settings).unwrap();
    index.set_durability(redb::Durability::Immediate);

    index.update().unwrap();
    assert_eq!(index.block_height().unwrap(), Some(tip));

    core.invalidate_tip();
    core.mine_blocks(2);
    index.update().unwrap();
    assert_eq!(index.block_height().unwrap(), Some(Height(tip.n() + 1)));

    let reference =
      Index::open(&settings.with_inscription_history_at(tempdir.path().join("reference.redb")))
        .unwrap();
    reference.update().unwrap();

    let expected = history_tables(&reference);
    assert!(expected.len() > 6, "{expected:#?}");
    pretty_assert_eq!(history_tables(&index), expected);
  }

  /// The backfill deletes the savepoints from before it and leaves one of its
  /// own, which is the only one until ord takes its next. A reorg of a block
  /// indexed in between restores it.
  #[test]
  fn the_backfill_leaves_a_savepoint_for_the_blocks_after_it() {
    let mut context = Context::builder().build();
    context.index.set_durability(redb::Durability::Immediate);
    mine_every_kind_of_move(&context);

    backfill(&context).unwrap();
    let height = context.index.block_height().unwrap().unwrap().n();

    assert_eq!(
      context
        .index
        .begin_write()
        .unwrap()
        .list_persistent_savepoints()
        .unwrap()
        .count(),
      1
    );

    let settings = context
      .index
      .settings
      .with_inscription_history_at(context.index.path.clone());
    let Context {
      index,
      core,
      tempdir,
    } = context;
    drop(index);
    let mut index = Index::open(&settings).unwrap();
    index.set_durability(redb::Durability::Immediate);

    while core.height() > u64::from(height) + 1 {
      core.invalidate_tip();
    }
    index.update().unwrap();
    assert_eq!(index.block_height().unwrap(), Some(Height(height + 1)));

    core.invalidate_tip();
    core.mine_blocks(2);
    index.update().unwrap();
    assert_eq!(index.block_height().unwrap(), Some(Height(height + 2)));

    let reference =
      Index::open(&settings.with_inscription_history_at(tempdir.path().join("reference.redb")))
        .unwrap();
    reference.update().unwrap();

    let expected = history_tables(&reference);
    assert!(expected.len() > 6, "{expected:#?}");
    pretty_assert_eq!(history_tables(&index), expected);
  }

  #[test]
  fn history_requires_inscription_index() {
    assert_eq!(
      Context::builder()
        .args(["--index-inscription-history", "--no-index-inscriptions"])
        .try_build()
        .err()
        .unwrap()
        .to_string(),
      "--index-inscription-history cannot be used with --no-index-inscriptions"
    );
  }

  #[test]
  fn index_built_without_history_is_refused_with_history_flag() {
    let tempdir = {
      let context = Context::builder().build();
      assert!(!context.index.has_inscription_history_index());
      context.tempdir
    };

    let error = Context::builder()
      .arg("--index-inscription-history")
      .tempdir(tempdir)
      .try_build()
      .err()
      .unwrap()
      .to_string();

    assert!(
      error.ends_with(
        "was built without --index-inscription-history, rebuild the index to record inscription history"
      ),
      "{error}"
    );
  }

  #[test]
  fn index_built_with_history_keeps_recording_without_the_flag() {
    let tempdir = {
      let context = Context::builder()
        .arg("--index-inscription-history")
        .build();
      context.tempdir
    };

    let context = Context::builder().tempdir(tempdir).build();

    assert!(context.index.has_inscription_history_index());

    context.mine_blocks(1);
    let txid = context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    context.mine_blocks(1);

    assert_eq!(
      inscription_history(&context, InscriptionId { txid, index: 0 }).len(),
      1
    );
  }
}
