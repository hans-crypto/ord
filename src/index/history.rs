//! Inscription history, recorded with `--index-inscription-history`.
//!
//! ord's other tables hold where an inscription is now: a spent output's
//! entry is deleted. This module keeps one row per move instead, written by
//! the inscription updater into the same write transaction as the location
//! it describes. A crash therefore loses a row only together with the block
//! that produced it, and a reorg removes it through the same savepoint
//! restore that removes the block.
//!
//! Rows are keyed by `(height, index within the block)`. Three multimaps
//! point at them: by sequence number, by transaction id and by script pubkey.
//! Script pubkeys are stored raw, so outputs without an address (`OP_RETURN`,
//! non-standard scripts) are kept as well.

use {
  super::*,
  redb::{ReadTransaction, StorageError},
};

/// `(height, index of the move within the block)`
pub(crate) type HistoryKey = (u32, u32);

pub(crate) type HistoryEntryValue = (
  u8,                    // flags
  SatPointValue,         // new satpoint
  Vec<u8>,               // new script pubkey
  Option<SatPointValue>, // old satpoint
  Vec<u8>,               // old script pubkey
  u32,                   // sequence number
  TxidValue,             // txid
  u64,                   // value of the output holding the inscription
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
  /// `None` for a creation.
  pub(crate) old_satpoint: Option<SatPoint>,
  /// Empty for a creation.
  pub(crate) old_script_pubkey: Vec<u8>,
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
      old_satpoint,
      old_script_pubkey,
      sequence_number,
      txid,
      value,
    ): HistoryEntryValue,
  ) -> Self {
    Self {
      flags,
      new_satpoint: SatPoint::load(new_satpoint),
      new_script_pubkey,
      old_satpoint: old_satpoint.map(SatPoint::load),
      old_script_pubkey,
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
      self.old_satpoint.map(SatPoint::store),
      self.old_script_pubkey,
      self.sequence_number,
      self.txid.store(),
      self.value,
    )
  }
}

/// Writes history rows for one block into the index's write transaction.
pub(super) struct HistoryWriter<'tx> {
  entries: Table<'tx, HistoryKey, HistoryEntryValue>,
  height: u32,
  next_index: u32,
  script_pubkey_to_history: MultimapTable<'tx, &'static [u8], HistoryKey>,
  sequence_number_to_history: MultimapTable<'tx, u32, HistoryKey>,
  transaction_id_to_history: MultimapTable<'tx, &'static TxidValue, HistoryKey>,
}

impl<'tx> HistoryWriter<'tx> {
  pub(super) fn new(wtx: &'tx WriteTransaction, height: u32) -> Result<Self> {
    Ok(Self {
      entries: wtx.open_table(HISTORY_KEY_TO_HISTORY_ENTRY)?,
      height,
      next_index: 0,
      script_pubkey_to_history: wtx.open_multimap_table(SCRIPT_PUBKEY_TO_HISTORY)?,
      sequence_number_to_history: wtx.open_multimap_table(SEQUENCE_NUMBER_TO_HISTORY)?,
      transaction_id_to_history: wtx.open_multimap_table(TRANSACTION_ID_TO_HISTORY)?,
    })
  }

  pub(super) fn record(&mut self, entry: HistoryEntry) -> Result {
    let key = (self.height, self.next_index);
    self.next_index += 1;

    self
      .sequence_number_to_history
      .insert(entry.sequence_number, key)?;

    self
      .transaction_id_to_history
      .insert(&entry.txid.store(), key)?;

    // A move to fees also belongs to the coinbase that received it.
    if entry.has_output() && entry.new_satpoint.outpoint.txid != entry.txid {
      self
        .transaction_id_to_history
        .insert(&entry.new_satpoint.outpoint.txid.store(), key)?;
    }

    if entry.old_satpoint.is_some() {
      self
        .script_pubkey_to_history
        .insert(entry.old_script_pubkey.as_slice(), key)?;
    }

    if entry.has_output()
      && (entry.old_satpoint.is_none() || entry.new_script_pubkey != entry.old_script_pubkey)
    {
      self
        .script_pubkey_to_history
        .insert(entry.new_script_pubkey.as_slice(), key)?;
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

    let keys = Self::page_of_keys(
      rtx
        .open_multimap_table(SEQUENCE_NUMBER_TO_HISTORY)?
        .get(sequence_number)?,
      page_size,
      page_index,
    )?;

    self.load_moves(&rtx, keys, page_size).map(Some)
  }

  /// The last `n` moves of an inscription, oldest first, and the number of
  /// all its moves.
  pub(crate) fn get_latest_inscription_moves(
    &self,
    inscription_id: InscriptionId,
    n: usize,
  ) -> Result<(Vec<api::InscriptionMove>, u64)> {
    let rtx = self.database.begin_read()?;

    let Some(sequence_number) = rtx
      .open_table(INSCRIPTION_ID_TO_SEQUENCE_NUMBER)?
      .get(&inscription_id.store())?
      .map(|guard| guard.value())
    else {
      return Ok((Vec::new(), 0));
    };

    let keys = rtx
      .open_multimap_table(SEQUENCE_NUMBER_TO_HISTORY)?
      .get(sequence_number)?;

    let count = keys.len();

    let mut keys = keys
      .rev()
      .take(n)
      .map(|result| result.map(|key| key.value()))
      .collect::<Result<Vec<HistoryKey>, StorageError>>()?;

    keys.reverse();

    let (moves, _) = self.load_moves(&rtx, keys, n)?;

    Ok((moves, count))
  }

  pub(crate) fn get_transaction_history_paginated(
    &self,
    txid: Txid,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let rtx = self.database.begin_read()?;

    let keys = Self::page_of_keys(
      rtx
        .open_multimap_table(TRANSACTION_ID_TO_HISTORY)?
        .get(&txid.store())?,
      page_size,
      page_index,
    )?;

    self.load_moves(&rtx, keys, page_size)
  }

  pub(crate) fn get_script_pubkey_history_paginated(
    &self,
    script_pubkey: &Script,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let rtx = self.database.begin_read()?;

    let keys = Self::page_of_keys(
      rtx
        .open_multimap_table(SCRIPT_PUBKEY_TO_HISTORY)?
        .get(script_pubkey.as_bytes())?,
      page_size,
      page_index,
    )?;

    self.load_moves(&rtx, keys, page_size)
  }

  /// Moves in the block at `height`, with that block's hash read in the same
  /// read transaction, so a consumer can tell when a reorg replaced the block.
  pub(crate) fn get_block_history_paginated(
    &self,
    height: u32,
    page_size: usize,
    page_index: usize,
  ) -> Result<Option<(BlockHash, Vec<api::InscriptionMove>, bool)>> {
    let rtx = self.database.begin_read()?;

    let Some(header) = rtx
      .open_table(HEIGHT_TO_BLOCK_HEADER)?
      .get(height)?
      .map(|guard| Header::load(*guard.value()))
    else {
      return Ok(None);
    };

    let keys = rtx
      .open_table(HISTORY_KEY_TO_HISTORY_ENTRY)?
      .range((height, 0)..=(height, u32::MAX))?
      .skip(page_index.saturating_mul(page_size))
      .take(page_size.saturating_add(1))
      .map(|result| result.map(|(key, _)| key.value()))
      .collect::<Result<Vec<HistoryKey>, StorageError>>()?;

    let (moves, more) = self.load_moves(&rtx, keys, page_size)?;

    Ok(Some((header.block_hash(), moves, more)))
  }

  /// Takes one page plus one key, so `load_moves` can tell whether there is a
  /// next page.
  fn page_of_keys(
    keys: redb::MultimapValue<HistoryKey>,
    page_size: usize,
    page_index: usize,
  ) -> Result<Vec<HistoryKey>> {
    Ok(
      keys
        .skip(page_index.saturating_mul(page_size))
        .take(page_size.saturating_add(1))
        .map(|result| result.map(|key| key.value()))
        .collect::<Result<Vec<HistoryKey>, StorageError>>()?,
    )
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

      let (old_script_pubkey, old_address) = if entry.old_satpoint.is_some() {
        script(entry.old_script_pubkey)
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
        old_address,
        old_satpoint: entry.old_satpoint,
        old_script_pubkey,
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
        .args(["--index-addresses", "--index-inscription-history"])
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
    old: Option<(SatPoint, ScriptBuf)>,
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

    let (old_satpoint, old_script_pubkey) = old.unzip();

    api::InscriptionMove {
      burned: false,
      created: old_satpoint.is_none(),
      fee: false,
      height,
      index,
      inscription_id,
      inscription_number: entry.inscription_number,
      lost: false,
      new_address: regtest_address(&txout.script_pubkey),
      new_satpoint,
      new_script_pubkey: Some(txout.script_pubkey),
      old_address: old_script_pubkey.as_deref().and_then(regtest_address),
      old_satpoint,
      old_script_pubkey,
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

      let creation = expected(&context, (2, 0), create_txid, id, None, created_at);
      let transfer = expected(
        &context,
        (3, 0),
        transfer_txid,
        id,
        Some((created_at, address(0).script_pubkey())),
        transferred_to,
      );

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
      pretty_assert_eq!(
        address_history(&context, &address(0)),
        [creation, transfer.clone()]
      );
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

      let (_, moves, more) = context
        .index
        .get_block_history_paginated(3, 100, 0)
        .unwrap()
        .unwrap();

      assert!(!more);
      assert_eq!(
        moves
          .iter()
          .map(|inscription_move| (inscription_move.index, inscription_move.txid))
          .collect::<Vec<_>>(),
        [(0, first), (1, second)]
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

      let created_at = SatPoint {
        outpoint: OutPoint::new(create_txid, 0),
        offset: 0,
      };

      let mut to_fees = expected(
        &context,
        (3, 0),
        fee_txid,
        id,
        Some((created_at, address(0).script_pubkey())),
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
        None,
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
          old_address: None,
          old_satpoint: None,
          old_script_pubkey: None,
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

      let created_at = SatPoint {
        outpoint: OutPoint::new(create_txid, 0),
        offset: 0,
      };

      let mut burn = expected(
        &context,
        (3, 0),
        burn_txid,
        id,
        Some((created_at, address(0).script_pubkey())),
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
          old_address: None,
          old_satpoint: None,
          old_script_pubkey: None,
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
          None,
          created_at
        )]
      );
      assert!(transaction_history(&context, transfer_txid).is_empty());
      assert!(address_history(&context, &address(1)).is_empty());
      assert!(
        context
          .index
          .get_block_history_paginated(8, 100, 0)
          .unwrap()
          .unwrap()
          .1
          .is_empty()
      );
    }
  }

  #[test]
  fn history_requires_address_index() {
    assert_eq!(
      Context::builder()
        .arg("--index-inscription-history")
        .try_build()
        .err()
        .unwrap()
        .to_string(),
      "--index-inscription-history requires --index-addresses"
    );
  }

  #[test]
  fn history_requires_inscription_index() {
    assert_eq!(
      Context::builder()
        .args([
          "--index-addresses",
          "--index-inscription-history",
          "--no-index-inscriptions"
        ])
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
      let context = Context::builder().arg("--index-addresses").build();
      assert!(!context.index.has_inscription_history_index());
      context.tempdir
    };

    let error = Context::builder()
      .args(["--index-addresses", "--index-inscription-history"])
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
        .args(["--index-addresses", "--index-inscription-history"])
        .build();
      context.tempdir
    };

    let context = Context::builder()
      .arg("--index-addresses")
      .tempdir(tempdir)
      .build();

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
