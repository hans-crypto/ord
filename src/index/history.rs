use {super::*, redb::ReadTransaction};

/// Sequence number of the inscription, and position of the move among the
/// inscription's moves.
pub(crate) type MoveKey = (u32, u32);

pub(crate) type MoveValue = (
  bool,          // burned
  u32,           // height
  SatPointValue, // satpoint
  Vec<u8>,       // script pubkey, empty if it has no address
  TxidValue,     // txid
  Option<u64>,   // output value
);

pub(super) struct HistoryUpdater<'tx> {
  chain: Chain,
  height: u32,
  script_pubkey_to_move: Table<'tx, (&'static [u8], u32), MoveKey>,
  sequence_number_to_move: Table<'tx, MoveKey, MoveValue>,
  transaction_id_to_move: Table<'tx, (&'static [u8], u32), MoveKey>,
}

impl<'tx> HistoryUpdater<'tx> {
  pub(super) fn new(wtx: &'tx WriteTransaction, chain: Chain, height: u32) -> Result<Self> {
    Ok(Self {
      chain,
      height,
      script_pubkey_to_move: wtx.open_table(SCRIPT_PUBKEY_TO_MOVE)?,
      sequence_number_to_move: wtx.open_table(SEQUENCE_NUMBER_TO_MOVE)?,
      transaction_id_to_move: wtx.open_table(TRANSACTION_ID_TO_MOVE)?,
    })
  }

  /// `txout` is `None` if the inscription is lost or unbound.
  pub(super) fn index_move(
    &mut self,
    satpoint: SatPoint,
    sequence_number: u32,
    txid: Txid,
    txout: Option<&TxOut>,
  ) -> Result {
    let position = self
      .sequence_number_to_move
      .range((sequence_number, 0)..=(sequence_number, u32::MAX))?
      .next_back()
      .transpose()?
      .map_or(0, |(key, _)| key.value().1 + 1);

    let key = (sequence_number, position);

    // Script pubkeys without an address can be as large as a block and receive
    // many inscriptions at once, so they aren't stored.
    let script_pubkey = txout
      .map(|txout| &txout.script_pubkey)
      .filter(|script_pubkey| self.chain.address_from_script(script_pubkey).is_ok())
      .map(|script_pubkey| script_pubkey.to_bytes())
      .unwrap_or_default();

    if !script_pubkey.is_empty() {
      Self::append(&mut self.script_pubkey_to_move, &script_pubkey, key)?;
    }

    Self::append(&mut self.transaction_id_to_move, txid.as_ref(), key)?;

    // Inscriptions spent as fee are moved by the transaction which paid the
    // fee, and are also listed under the coinbase transaction they end up in.
    if txout.is_some() && satpoint.outpoint.txid != txid {
      Self::append(
        &mut self.transaction_id_to_move,
        satpoint.outpoint.txid.as_ref(),
        key,
      )?;
    }

    self.sequence_number_to_move.insert(
      key,
      (
        txout.is_some_and(|txout| txout.script_pubkey.is_op_return()),
        self.height,
        satpoint.store(),
        script_pubkey,
        txid.store(),
        txout.map(|txout| txout.value.to_sat()),
      ),
    )?;

    Ok(())
  }

  fn append(
    table: &mut Table<(&'static [u8], u32), MoveKey>,
    subject: &[u8],
    key: MoveKey,
  ) -> Result {
    let position = table
      .range((subject, 0)..=(subject, u32::MAX))?
      .next_back()
      .transpose()?
      .map_or(0, |(key, _)| key.value().1 + 1);

    table.insert((subject, position), key)?;

    Ok(())
  }
}

impl Index {
  pub(crate) fn get_moves_by_script_pubkey_paginated(
    &self,
    script_pubkey: &Script,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    self.get_moves_paginated(
      SCRIPT_PUBKEY_TO_MOVE,
      script_pubkey.as_bytes(),
      page_size,
      page_index,
    )
  }

  pub(crate) fn get_moves_by_transaction_id_paginated(
    &self,
    txid: Txid,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    self.get_moves_paginated(TRANSACTION_ID_TO_MOVE, txid.as_ref(), page_size, page_index)
  }

  pub(crate) fn get_moves_by_sequence_number_paginated(
    &self,
    sequence_number: u32,
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let rtx = self.database.begin_read()?;

    let start = Self::page_start(page_size, page_index)?;

    let keys = rtx
      .open_table(SEQUENCE_NUMBER_TO_MOVE)?
      .range((sequence_number, start)..=(sequence_number, u32::MAX))?
      .take(page_size.saturating_add(1))
      .map(|result| result.map(|(key, _)| key.value()))
      .collect::<Result<Vec<MoveKey>, StorageError>>()?;

    self.load_moves(&rtx, keys, page_size)
  }

  /// The latest `n` moves, oldest first, and the number of all moves.
  pub(crate) fn get_latest_moves(
    &self,
    inscription_id: InscriptionId,
    n: u32,
  ) -> Result<(Vec<api::InscriptionMove>, u32)> {
    let rtx = self.database.begin_read()?;

    let sequence_number = rtx
      .open_table(INSCRIPTION_ID_TO_SEQUENCE_NUMBER)?
      .get(&inscription_id.store())?
      .ok_or_else(|| anyhow!("inscription {inscription_id} not found"))?
      .value();

    let count = rtx
      .open_table(SEQUENCE_NUMBER_TO_MOVE)?
      .range((sequence_number, 0)..=(sequence_number, u32::MAX))?
      .next_back()
      .transpose()?
      .map_or(0, |(key, _)| key.value().1 + 1);

    let keys = (count.saturating_sub(n)..count)
      .map(|position| (sequence_number, position))
      .collect();

    let (moves, _) = self.load_moves(&rtx, keys, n.into_usize())?;

    Ok((moves, count))
  }

  fn get_moves_paginated(
    &self,
    table: TableDefinition<(&'static [u8], u32), MoveKey>,
    subject: &[u8],
    page_size: usize,
    page_index: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let rtx = self.database.begin_read()?;

    let start = Self::page_start(page_size, page_index)?;

    let keys = rtx
      .open_table(table)?
      .range((subject, start)..=(subject, u32::MAX))?
      .take(page_size.saturating_add(1))
      .map(|result| result.map(|(_, key)| key.value()))
      .collect::<Result<Vec<MoveKey>, StorageError>>()?;

    self.load_moves(&rtx, keys, page_size)
  }

  fn page_start(page_size: usize, page_index: usize) -> Result<u32> {
    page_index
      .checked_mul(page_size)
      .and_then(|start| u32::try_from(start).ok())
      .ok_or_else(|| anyhow!("page index {page_index} out of range"))
  }

  fn load_moves(
    &self,
    rtx: &ReadTransaction,
    mut keys: Vec<MoveKey>,
    page_size: usize,
  ) -> Result<(Vec<api::InscriptionMove>, bool)> {
    let more = keys.len() > page_size;

    if more {
      keys.pop();
    }

    let sequence_number_to_entry = rtx.open_table(SEQUENCE_NUMBER_TO_INSCRIPTION_ENTRY)?;
    let sequence_number_to_move = rtx.open_table(SEQUENCE_NUMBER_TO_MOVE)?;

    let mut moves = Vec::new();

    for key in keys {
      let (burned, height, satpoint, script_pubkey, txid, value) =
        sequence_number_to_move.get(key)?.unwrap().value();

      let entry = InscriptionEntry::load(sequence_number_to_entry.get(key.0)?.unwrap().value());

      moves.push(api::InscriptionMove {
        address: self
          .settings
          .chain()
          .address_from_script(Script::from_bytes(&script_pubkey))
          .ok()
          .map(|address| uncheck(&address)),
        burned,
        height,
        inscription_id: entry.id,
        inscription_number: entry.inscription_number,
        satpoint: SatPoint::load(satpoint),
        txid: Txid::load(txid),
        value,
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

  /// Creates an inscription by spending the coinbase of `block`.
  pub(crate) fn create(context: &Context, block: usize) -> InscriptionId {
    let txid = context.core.broadcast_tx(TransactionTemplate {
      inputs: &[(block, 0, 0, inscription("text/plain", "hello").to_witness())],
      recipient: Some(address(0)),
      ..default()
    });
    context.mine_blocks(1);
    InscriptionId { txid, index: 0 }
  }

  /// The move of inscription 0 to offset 0 of the first output of `txid`.
  pub(crate) fn first_output(
    inscription_id: InscriptionId,
    height: u32,
    txid: Txid,
    address: Address,
  ) -> api::InscriptionMove {
    api::InscriptionMove {
      address: Some(uncheck(&address)),
      burned: false,
      height,
      inscription_id,
      inscription_number: 0,
      satpoint: SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      txid,
      value: Some(50 * COIN_VALUE),
    }
  }

  pub(crate) fn regtest_address(n: u32) -> Address {
    Chain::Regtest
      .address_from_script(&address(n).script_pubkey())
      .unwrap()
  }

  #[track_caller]
  fn all((moves, more): (Vec<api::InscriptionMove>, bool)) -> Vec<api::InscriptionMove> {
    assert!(!more);
    moves
  }

  #[track_caller]
  pub(crate) fn inscription_moves(
    context: &Context,
    id: InscriptionId,
  ) -> Vec<api::InscriptionMove> {
    let entry = context.index.get_inscription_entry(id).unwrap().unwrap();
    all(
      context
        .index
        .get_moves_by_sequence_number_paginated(entry.sequence_number, 100, 0)
        .unwrap(),
    )
  }

  #[track_caller]
  pub(crate) fn transaction_moves(context: &Context, txid: Txid) -> Vec<api::InscriptionMove> {
    all(
      context
        .index
        .get_moves_by_transaction_id_paginated(txid, 100, 0)
        .unwrap(),
    )
  }

  #[track_caller]
  pub(crate) fn script_pubkey_moves(
    context: &Context,
    script_pubkey: &Script,
  ) -> Vec<api::InscriptionMove> {
    all(
      context
        .index
        .get_moves_by_script_pubkey_paginated(script_pubkey, 100, 0)
        .unwrap(),
    )
  }

  #[test]
  fn creation_and_transfer() {
    for context in configurations() {
      context.mine_blocks(1);

      let id = create(&context, 1);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, default())],
        recipient: Some(address(1)),
        ..default()
      });
      context.mine_blocks(1);

      let moves = [
        first_output(id, 2, id.txid, regtest_address(0)),
        first_output(id, 3, txid, regtest_address(1)),
      ];

      pretty_assert_eq!(inscription_moves(&context, id), moves);
      pretty_assert_eq!(transaction_moves(&context, id.txid), moves[..1]);
      pretty_assert_eq!(transaction_moves(&context, txid), moves[1..]);
      pretty_assert_eq!(
        script_pubkey_moves(&context, &address(0).script_pubkey()),
        moves[..1]
      );
      pretty_assert_eq!(
        script_pubkey_moves(&context, &address(1).script_pubkey()),
        moves[1..]
      );
    }
  }

  #[test]
  fn multiple_inscriptions_moved_by_one_transaction() {
    for context in configurations() {
      context.mine_blocks(2);

      let first = create(&context, 1);
      let second = create(&context, 2);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(3, 1, 0, default()), (4, 1, 0, default())],
        ..default()
      });
      context.mine_blocks(1);

      assert_eq!(
        transaction_moves(&context, txid)
          .into_iter()
          .map(|m| (m.inscription_id, m.inscription_number, m.satpoint.offset))
          .collect::<Vec<(InscriptionId, i32, u64)>>(),
        [(first, 0, 0), (second, 1, 50 * COIN_VALUE)]
      );
    }
  }

  #[test]
  fn moves_to_fee() {
    for context in configurations() {
      context.mine_blocks(1);

      let create_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        fee: 50 * COIN_VALUE,
        ..default()
      });
      let create_coinbase = context.mine_blocks(1)[0].txdata[0].compute_txid();

      let id = InscriptionId {
        txid: create_txid,
        index: 0,
      };

      let transfer_txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 0, 0, default())],
        fee: 100 * COIN_VALUE,
        outputs: 0,
        ..default()
      });
      let transfer_coinbase = context.mine_blocks(1)[0].txdata[0].compute_txid();

      let moves = inscription_moves(&context, id);

      assert_eq!(
        moves
          .iter()
          .map(|m| (m.height, m.txid, m.satpoint, m.value))
          .collect::<Vec<(u32, Txid, SatPoint, Option<u64>)>>(),
        [
          (
            2,
            create_txid,
            SatPoint {
              outpoint: OutPoint::new(create_coinbase, 0),
              offset: 50 * COIN_VALUE,
            },
            Some(100 * COIN_VALUE),
          ),
          (
            3,
            transfer_txid,
            SatPoint {
              outpoint: OutPoint::new(transfer_coinbase, 0),
              offset: 100 * COIN_VALUE,
            },
            Some(150 * COIN_VALUE),
          ),
        ]
      );

      for txid in [create_txid, create_coinbase] {
        pretty_assert_eq!(transaction_moves(&context, txid), moves[..1]);
      }

      for txid in [transfer_txid, transfer_coinbase] {
        pretty_assert_eq!(transaction_moves(&context, txid), moves[1..]);
      }
    }
  }

  #[test]
  fn lost_inscription() {
    for context in configurations() {
      context.mine_blocks(1);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
        fee: 50 * COIN_VALUE,
        ..default()
      });
      let coinbase = context.mine_blocks_with_subsidy(1, 0)[0].txdata[0].compute_txid();

      let id = InscriptionId { txid, index: 0 };

      let expected = [api::InscriptionMove {
        address: None,
        burned: false,
        height: 2,
        inscription_id: id,
        inscription_number: 0,
        satpoint: SatPoint {
          outpoint: OutPoint::null(),
          offset: 0,
        },
        txid,
        value: None,
      }];

      pretty_assert_eq!(inscription_moves(&context, id), expected);
      pretty_assert_eq!(transaction_moves(&context, txid), expected);
      assert_eq!(transaction_moves(&context, coinbase), []);
      assert_eq!(transaction_moves(&context, Txid::all_zeros()), []);
    }
  }

  #[test]
  fn unbound_inscription_created_in_op_return_output() {
    for context in configurations() {
      context.mine_blocks(1);

      context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(1, 0, 0, default())],
        fee: 50 * COIN_VALUE,
        ..default()
      });
      context.mine_blocks(1);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[
          (2, 1, 0, inscription("text/plain", "hello").to_witness()),
          (2, 0, 0, default()),
        ],
        outputs: 0,
        op_return_index: Some(0),
        op_return_value: Some(COIN_VALUE),
        op_return: Some(ScriptBuf::new_op_return([])),
        ..default()
      });
      context.mine_blocks(1);

      let id = InscriptionId { txid, index: 0 };

      pretty_assert_eq!(
        inscription_moves(&context, id),
        [api::InscriptionMove {
          address: None,
          burned: false,
          height: 3,
          inscription_id: id,
          inscription_number: 0,
          satpoint: SatPoint {
            outpoint: unbound_outpoint(),
            offset: 0,
          },
          txid,
          value: None,
        }]
      );
    }
  }

  #[test]
  fn burn_does_not_store_script_pubkey() {
    for context in configurations() {
      context.mine_blocks(1);

      let id = create(&context, 1);

      let script_pubkey =
        ScriptBuf::new_op_return(<&script::PushBytes>::try_from([0; 50_000].as_slice()).unwrap());

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, default())],
        outputs: 0,
        op_return_index: Some(0),
        op_return_value: Some(50 * COIN_VALUE),
        op_return: Some(script_pubkey.clone()),
        ..default()
      });
      context.mine_blocks(1);

      pretty_assert_eq!(
        transaction_moves(&context, txid),
        [api::InscriptionMove {
          address: None,
          burned: true,
          ..first_output(id, 3, txid, regtest_address(0))
        }]
      );

      assert_eq!(script_pubkey_moves(&context, &script_pubkey), []);

      let rtx = context.index.database.begin_read().unwrap();
      let (_, _, _, stored, _, _) = rtx
        .open_table(SEQUENCE_NUMBER_TO_MOVE)
        .unwrap()
        .get((0, 1))
        .unwrap()
        .unwrap()
        .value();
      assert_eq!(stored, Vec::<u8>::new());
    }
  }

  #[test]
  fn reorg_removes_moves() {
    for mut context in configurations() {
      context.index.set_durability(redb::Durability::Immediate);

      context.mine_blocks(1);

      let id = create(&context, 1);

      context.mine_blocks(5);

      let txid = context.core.broadcast_tx(TransactionTemplate {
        inputs: &[(2, 1, 0, default())],
        recipient: Some(address(1)),
        ..default()
      });
      context.mine_blocks(1);

      assert_eq!(inscription_moves(&context, id).len(), 2);

      context.core.invalidate_tip();
      context.mine_blocks(2);

      pretty_assert_eq!(
        inscription_moves(&context, id),
        [first_output(id, 2, id.txid, regtest_address(0))]
      );
      assert_eq!(transaction_moves(&context, txid), []);
      assert_eq!(
        script_pubkey_moves(&context, &address(1).script_pubkey()),
        []
      );
    }
  }

  #[test]
  fn pagination() {
    for context in configurations() {
      context.mine_blocks(5);

      let ids = (1..=5)
        .map(|block| create(&context, block))
        .collect::<Vec<InscriptionId>>();

      let page = |page_index| {
        context
          .index
          .get_moves_by_script_pubkey_paginated(&address(0).script_pubkey(), 2, page_index)
          .map(|(moves, more)| {
            (
              moves
                .into_iter()
                .map(|m| m.inscription_id)
                .collect::<Vec<InscriptionId>>(),
              more,
            )
          })
      };

      assert_eq!(page(0).unwrap(), (ids[0..2].to_vec(), true));
      assert_eq!(page(1).unwrap(), (ids[2..4].to_vec(), true));
      assert_eq!(page(2).unwrap(), (ids[4..5].to_vec(), false));
      assert_eq!(page(3).unwrap(), (Vec::new(), false));

      for page_index in [usize::MAX, usize::try_from(u32::MAX).unwrap()] {
        assert_eq!(
          page(page_index).unwrap_err().to_string(),
          format!("page index {page_index} out of range"),
        );
      }

      // pages are read by position, without visiting the preceding moves
      let wtx = context.index.begin_write().unwrap();
      wtx
        .open_table(SCRIPT_PUBKEY_TO_MOVE)
        .unwrap()
        .retain(|(_, position), _| position == 4)
        .unwrap();
      wtx.commit().unwrap();

      assert_eq!(page(2).unwrap(), (ids[4..5].to_vec(), false));
    }
  }

  #[test]
  fn latest_moves() {
    for context in configurations() {
      context.mine_blocks(1);

      let id = create(&context, 1);

      for block in 2..4 {
        context.core.broadcast_tx(TransactionTemplate {
          inputs: &[(block, 1, 0, default())],
          ..default()
        });
        context.mine_blocks(1);
      }

      let moves = inscription_moves(&context, id);
      assert_eq!(moves.len(), 3);

      pretty_assert_eq!(
        context.index.get_latest_moves(id, 2).unwrap(),
        (moves[1..].to_vec(), 3)
      );
      pretty_assert_eq!(context.index.get_latest_moves(id, 4).unwrap(), (moves, 3));
    }
  }

  #[test]
  fn history_requires_inscription_index() {
    assert!(
      !Context::builder()
        .args(["--index-inscription-history", "--no-index-inscriptions"])
        .build()
        .index
        .has_inscription_history_index()
    );
  }

  #[test]
  fn history_is_enabled_when_index_is_created() {
    for enabled in [false, true] {
      let mut builder = Context::builder();
      if enabled {
        builder = builder.arg("--index-inscription-history");
      }
      let tempdir = builder.build().tempdir;

      let mut builder = Context::builder().tempdir(tempdir);
      if !enabled {
        builder = builder.arg("--index-inscription-history");
      }
      let context = builder.build();

      assert_eq!(context.index.has_inscription_history_index(), enabled);

      context.mine_blocks(1);
      let id = create(&context, 1);
      assert_eq!(inscription_moves(&context, id).len(), usize::from(enabled));
    }
  }
}
