use super::*;

/// What a history page lists the inscription moves of.
pub(crate) enum HistorySubject {
  Address(Address),
  Block(u32),
  Inscription { id: InscriptionId, number: i32 },
  Transaction(Txid),
}

impl HistorySubject {
  pub(crate) fn href(&self) -> String {
    match self {
      Self::Address(address) => format!("/address/{address}"),
      Self::Block(height) => format!("/block/{height}"),
      Self::Inscription { id, .. } => format!("/inscription/{id}"),
      Self::Transaction(txid) => format!("/tx/{txid}"),
    }
  }

  pub(crate) fn history_path(&self) -> String {
    match self {
      Self::Address(address) => format!("/history/address/{address}"),
      Self::Block(height) => format!("/history/block/{height}"),
      Self::Inscription { id, .. } => format!("/history/inscription/{id}"),
      Self::Transaction(txid) => format!("/history/tx/{txid}"),
    }
  }
}

impl Display for HistorySubject {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    match self {
      Self::Address(address) => write!(f, "Address {address}"),
      Self::Block(height) => write!(f, "Block {height}"),
      Self::Inscription { number, .. } => write!(f, "Inscription {number}"),
      Self::Transaction(txid) => write!(f, "Transaction {txid}"),
    }
  }
}

#[derive(Boilerplate)]
pub(crate) struct HistoryHtml {
  pub(crate) chain: Chain,
  pub(crate) moves: Vec<api::InscriptionMove>,
  pub(crate) next_page: Option<usize>,
  pub(crate) prev_page: Option<usize>,
  pub(crate) subject: HistorySubject,
}

impl PageContent for HistoryHtml {
  fn title(&self) -> String {
    format!("Inscription History of {}", self.subject)
  }
}
