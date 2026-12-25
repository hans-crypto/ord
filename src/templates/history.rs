use super::*;

#[derive(Boilerplate)]
pub(crate) struct HistoryHtml {
  pub(crate) moves: InscriptionMovesHtml,
  pub(crate) next_page: Option<usize>,
  pub(crate) path: String,
  pub(crate) prev_page: Option<usize>,
  pub(crate) subject: String,
}

impl PageContent for HistoryHtml {
  fn title(&self) -> String {
    format!("{} History", self.subject)
  }
}
