use super::*;

/// A list of inscription moves, embedded in the transaction, inscription and
/// history pages.
#[derive(Boilerplate)]
pub(crate) struct InscriptionMovesHtml<'a> {
  pub(crate) chain: Chain,
  pub(crate) moves: &'a [api::InscriptionMove],
}

impl InscriptionMovesHtml<'_> {
  fn address(&self, script_pubkey: &Option<ScriptBuf>) -> Option<Address> {
    self.chain.address_from_script(script_pubkey.as_ref()?).ok()
  }
}
