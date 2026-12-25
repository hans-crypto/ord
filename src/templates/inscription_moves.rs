use super::*;

#[derive(Boilerplate, Debug, Default, PartialEq)]
pub struct InscriptionMovesHtml {
  pub moves: Vec<api::InscriptionMove>,
  pub show_inscription: bool,
  /// Transaction whose page the moves are on, and which isn't linked.
  pub txid: Option<Txid>,
}
