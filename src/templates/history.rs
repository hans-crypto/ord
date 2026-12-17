use super::*;

/// What a history page lists the inscription moves of.
pub(crate) enum HistorySubject {
  Address(Address),
  Inscription { id: InscriptionId, number: i32 },
  Transaction(Txid),
}

impl HistorySubject {
  /// The subject's own page. An address has one only with an address index.
  pub(crate) fn href(&self, address_index: bool) -> Option<String> {
    Some(match self {
      Self::Address(address) => {
        if !address_index {
          return None;
        }
        format!("/address/{address}")
      }
      Self::Inscription { id, .. } => format!("/inscription/{id}"),
      Self::Transaction(txid) => format!("/tx/{txid}"),
    })
  }

  pub(crate) fn history_path(&self) -> String {
    match self {
      Self::Address(address) => format!("/history/address/{address}"),
      Self::Inscription { id, .. } => format!("/history/inscription/{id}"),
      Self::Transaction(txid) => format!("/history/tx/{txid}"),
    }
  }
}

impl Display for HistorySubject {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    match self {
      Self::Address(address) => write!(f, "Address {address}"),
      Self::Inscription { number, .. } => write!(f, "Inscription {number}"),
      Self::Transaction(txid) => write!(f, "Transaction {txid}"),
    }
  }
}

#[derive(Boilerplate)]
pub(crate) struct HistoryHtml {
  pub(crate) address_index: bool,
  pub(crate) chain: Chain,
  pub(crate) moves: Vec<api::InscriptionMove>,
  pub(crate) next_page: Option<usize>,
  pub(crate) prev_page: Option<usize>,
  pub(crate) subject: HistorySubject,
}

impl HistoryHtml {
  fn moves_html(&self) -> InscriptionMovesHtml<'_> {
    InscriptionMovesHtml {
      chain: self.chain,
      moves: &self.moves,
      show_inscription: !matches!(self.subject, HistorySubject::Inscription { .. }),
      show_transaction: !matches!(self.subject, HistorySubject::Transaction(_)),
    }
  }
}

impl PageContent for HistoryHtml {
  fn title(&self) -> String {
    format!("Inscription History of {}", self.subject)
  }
}
