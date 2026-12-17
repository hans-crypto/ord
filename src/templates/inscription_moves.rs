use super::*;

/// A list of inscription moves, embedded in the transaction, inscription and
/// history pages. Each move names where the inscription went; where it came
/// from is the move before it, or the transaction's inputs.
#[derive(Boilerplate)]
pub(crate) struct InscriptionMovesHtml<'a> {
  pub(crate) chain: Chain,
  pub(crate) moves: &'a [api::InscriptionMove],
  /// Off on pages about a single inscription.
  pub(crate) show_inscription: bool,
  /// Off on the page of the transaction that made the moves.
  pub(crate) show_transaction: bool,
}

impl InscriptionMovesHtml<'_> {
  fn address(&self, script_pubkey: &Option<ScriptBuf>) -> Option<Address> {
    self.chain.address_from_script(script_pubkey.as_ref()?).ok()
  }
}
