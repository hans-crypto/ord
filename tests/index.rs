use {super::*, ord::subcommand::index::backfill_history::Output as BackfillOutput};

#[test]
fn run_is_an_alias_for_update() {
  let core = mockcore::spawn();
  core.mine_blocks(1);

  let tempdir = TempDir::new().unwrap();

  let index_path = tempdir.path().join("foo.redb");

  CommandBuilder::new(format!("--index {} index run", index_path.display()))
    .core(&core)
    .run_and_extract_stdout();

  assert!(index_path.is_file())
}

#[test]
fn custom_index_path() {
  let core = mockcore::spawn();
  core.mine_blocks(1);

  let tempdir = TempDir::new().unwrap();

  let index_path = tempdir.path().join("foo.redb");

  CommandBuilder::new(format!("--index {} index update", index_path.display()))
    .core(&core)
    .run_and_extract_stdout();

  assert!(index_path.is_file())
}

#[test]
fn re_opening_database_does_not_trigger_schema_check() {
  let core = mockcore::spawn();
  core.mine_blocks(1);

  let tempdir = TempDir::new().unwrap();

  let index_path = tempdir.path().join("foo.redb");

  CommandBuilder::new(format!("--index {} index update", index_path.display()))
    .core(&core)
    .run_and_extract_stdout();

  assert!(index_path.is_file());

  CommandBuilder::new(format!("--index {} index update", index_path.display()))
    .core(&core)
    .run_and_extract_stdout();
}

#[test]
fn export_inscription_number_to_id_tsv() {
  let core = mockcore::spawn();
  let ord = TestServer::spawn(&core);

  create_wallet(&core, &ord);

  let temp_dir = TempDir::new().unwrap();

  inscribe(&core, &ord);
  inscribe(&core, &ord);

  let (inscription, _) = inscribe(&core, &ord);

  core.mine_blocks(1);

  let tsv = CommandBuilder::new("index export --tsv foo.tsv")
    .core(&core)
    .temp_dir(Arc::new(temp_dir))
    .run_and_extract_file("foo.tsv");

  let entries: BTreeMap<i64, ord::Object> = tsv
    .lines()
    .filter(|line| !line.is_empty() && !line.starts_with('#'))
    .map(|line| {
      let value = line.split('\t').collect::<Vec<&str>>();
      let inscription_number = i64::from_str(value[0]).unwrap();
      let inscription_id = ord::Object::from_str(value[1]).unwrap();

      (inscription_number, inscription_id)
    })
    .collect();

  assert_eq!(
    entries.get(&2).unwrap(),
    &ord::Object::InscriptionId(inscription),
  );
}

/// A savepoint at every `index update` and two kept, so the preparation stops
/// `1 * (2 + 1)` blocks below the tip.
const SAVEPOINTS: &str = "--savepoint-interval 1 --max-savepoints 2";

#[test]
fn backfill_history_prepares_while_ord_runs_and_finishes_on_the_stopped_index() {
  let core = mockcore::spawn();
  core.mine_blocks(1);

  let tempdir = TempDir::new().unwrap();
  let index_path = tempdir.path().join("foo.redb");
  let scratch_path = tempdir.path().join("history-backfill.redb");
  let index = format!("--index {} {SAVEPOINTS}", index_path.display());

  let txid = core.broadcast_tx(TransactionTemplate {
    inputs: &[(
      1,
      0,
      0,
      envelope(&[b"ord", &[1], b"text/plain", &[], b"hello"]),
    )],
    ..default()
  });
  core.mine_blocks(1);

  core.broadcast_tx(TransactionTemplate {
    inputs: &[(2, 1, 0, Default::default())],
    ..default()
  });
  core.mine_blocks(3);

  CommandBuilder::new(format!("{index} index update"))
    .core(&core)
    .run_and_extract_stdout();

  assert_eq!(
    CommandBuilder::new(format!("{index} index backfill-history --prepare"))
      .core(&core)
      .run_and_deserialize_output::<BackfillOutput>(),
    BackfillOutput {
      height: Some(1),
      inscriptions: None,
      moves: None,
    }
  );
  assert!(scratch_path.is_file());

  core.mine_blocks(1);

  CommandBuilder::new(format!("{index} index update"))
    .core(&core)
    .run_and_extract_stdout();

  // The index rolls back to its older savepoint, from the update at height 5.
  assert_eq!(
    CommandBuilder::new(format!("{index} index backfill-history"))
      .core(&core)
      .run_and_deserialize_output::<BackfillOutput>(),
    BackfillOutput {
      height: Some(5),
      inscriptions: Some(1),
      moves: Some(2),
    }
  );
  assert!(!scratch_path.exists());

  CommandBuilder::new(format!("{index} --index-inscription-history index update"))
    .core(&core)
    .run_and_extract_stdout();

  let ord = TestServer::spawn_with_args(
    &core,
    &[
      "--index",
      index_path.to_str().unwrap(),
      "--index-inscription-history",
    ],
  );

  let history = ord.json_request(format!("/history/inscription/{txid}i0"));
  assert_eq!(history.status(), StatusCode::OK);
  let history: api::InscriptionHistory = serde_json::from_str(&history.text().unwrap()).unwrap();
  assert_eq!(history.moves.len(), 2);
  assert!(history.moves[0].created);
  assert_eq!(history.moves[1].height, 3);
}

#[test]
fn backfill_history_refuses_an_index_that_already_records_history() {
  let core = mockcore::spawn();
  core.mine_blocks(1);

  let tempdir = TempDir::new().unwrap();
  let index_path = tempdir.path().join("foo.redb");
  let index = format!(
    "--index {} --index-inscription-history",
    index_path.display()
  );

  CommandBuilder::new(format!("{index} index update"))
    .core(&core)
    .run_and_extract_stdout();

  CommandBuilder::new(format!("{index} index backfill-history"))
    .core(&core)
    .expected_stderr(format!(
      "error: index at `{}` already records inscription history\n",
      index_path.display()
    ))
    .expected_exit_code(1)
    .run_and_extract_stdout();
}

/// The index's oldest savepoint is from block 1, the preparation reached
/// further while ord was not running.
#[test]
fn backfill_history_refuses_a_preparation_past_the_oldest_savepoint() {
  let core = mockcore::spawn();
  core.mine_blocks(1);

  let tempdir = TempDir::new().unwrap();
  let index_path = tempdir.path().join("foo.redb");
  let index = format!("--index {} {SAVEPOINTS}", index_path.display());

  CommandBuilder::new(format!("{index} index update"))
    .core(&core)
    .run_and_extract_stdout();

  core.mine_blocks(5);

  assert_eq!(
    CommandBuilder::new(format!("{index} index backfill-history --prepare"))
      .core(&core)
      .run_and_deserialize_output::<BackfillOutput>()
      .height,
    Some(2)
  );

  CommandBuilder::new(format!("{index} index backfill-history"))
    .core(&core)
    .expected_stderr(format!(
      "error: history backfill at `{}` is past height 1, the index's oldest savepoint, let ord index further and run again\n",
      tempdir.path().join("history-backfill.redb").display()
    ))
    .expected_exit_code(1)
    .run_and_extract_stdout();
}
