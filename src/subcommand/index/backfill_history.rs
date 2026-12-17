use super::*;

/// Records the history of an existing index by indexing its blocks again
/// into a second index that holds only inscriptions and their history, then
/// copying that history over once both agree on every inscription.
#[derive(Debug, Parser)]
pub(crate) struct BackfillHistory {
  #[arg(
    long,
    help = "Index into <SCRATCH> without opening the index, so ord can keep running. Finish by running again without --prepare while ord is stopped."
  )]
  prepare: bool,
  #[arg(
    long,
    help = "Record history in <SCRATCH>. [default: history-backfill.redb next to the index]"
  )]
  scratch: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Output {
  pub height: Option<u32>,
  pub inscriptions: Option<u64>,
  pub moves: Option<u64>,
}

impl BackfillHistory {
  pub(crate) fn run(self, settings: Settings) -> SubcommandResult {
    let scratch_path = self
      .scratch
      .unwrap_or_else(|| settings.index().with_file_name("history-backfill.redb"));

    if self.prepare {
      // The final run rolls the index back to its oldest savepoint, which lies
      // at most this many blocks below the tip, and needs <SCRATCH> at or
      // below that height.
      let reach = settings
        .savepoint_interval()
        .saturating_mul(settings.max_savepoints().saturating_add(1));

      let tip = settings.bitcoin_rpc_client(None)?.get_block_count()?;

      let height_limit =
        u32::try_from(tip.saturating_sub(u64::try_from(reach)?)).unwrap_or(u32::MAX);

      let scratch = Index::open(
        &settings.for_history_backfill(
          scratch_path,
          Some(
            settings
              .height_limit()
              .map_or(height_limit, |limit| limit.min(height_limit)),
          ),
        ),
      )?;

      scratch.update()?;

      return Ok(Some(Box::new(Output {
        height: scratch.block_height()?.map(|height| height.n()),
        inscriptions: None,
        moves: None,
      })));
    }

    let index = Index::open(&settings.without_inscription_history())?;

    index.restore_oldest_savepoint()?;

    let Some(height) = index.block_height()? else {
      bail!("index at `{}` is empty", settings.index().display());
    };

    let scratch =
      Index::open(&settings.for_history_backfill(scratch_path.clone(), Some(height.n() + 1)))?;

    ensure!(
      scratch.block_count()? <= height.n() + 1,
      "history backfill at `{}` is past height {height}, the index's oldest savepoint, let ord index further and run again",
      scratch_path.display()
    );

    scratch.update()?;

    let (inscriptions, moves) = index.backfill_history(&scratch)?;

    drop(scratch);

    fs::remove_file(&scratch_path)?;

    Ok(Some(Box::new(Output {
      height: Some(height.n()),
      inscriptions: Some(inscriptions),
      moves: Some(moves),
    })))
  }
}
