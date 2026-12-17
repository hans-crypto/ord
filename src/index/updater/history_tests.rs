use {
  super::*,
  crate::index::history::tests::{
    address_history, configurations, expected, inscription_history, transaction_history,
  },
};

/// ord crashes after the inscription updater wrote a block's history into the
/// write transaction, before that transaction commits. While ord is down the
/// block is replaced by one that does not move the inscription. Nothing of the
/// lost block may survive.
#[test]
fn history_of_an_uncommitted_block_does_not_survive_a_crash() {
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
    let block = context.mine_blocks_with_update(1, false).remove(0);

    {
      let mut updater = Updater {
        height: 3,
        index: &context.index,
        outputs_cached: 0,
        outputs_traversed: 0,
        sat_ranges_since_flush: 0,
      };

      let (mut output_sender, mut txout_receiver) = Updater::spawn_fetcher(&context.index).unwrap();

      let mut wtx = context.index.begin_write().unwrap();

      updater
        .index_block(
          &mut output_sender,
          &mut txout_receiver,
          &mut wtx,
          block.into(),
          &mut HashMap::new(),
        )
        .unwrap();

      let entry = wtx
        .open_table(HISTORY_KEY_TO_HISTORY_ENTRY)
        .unwrap()
        .get((3, 0))
        .unwrap()
        .map(|guard| HistoryEntry::load(guard.value()));

      assert_eq!(entry.unwrap().txid, transfer_txid);

      // crash: the write transaction is dropped without a commit
    }

    context.core.invalidate_tip();
    context.mine_blocks(1);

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
