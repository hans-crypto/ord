//! Inscription history routes, served with `--index-inscription-history`.
//! Each route answers HTML, or JSON with `Accept: application/json`.

use super::*;

fn require_history_index(index: &Index) -> ServerResult<()> {
  if index.has_inscription_history_index() {
    Ok(())
  } else {
    Err(ServerError::NotFound(
      "this server has no inscription history index".to_string(),
    ))
  }
}

fn respond(
  server_config: Arc<ServerConfig>,
  accept_json: bool,
  subject: HistorySubject,
  page: usize,
  (moves, more): (Vec<api::InscriptionMove>, bool),
) -> Response {
  if accept_json {
    Json(api::InscriptionHistory { more, moves, page }).into_response()
  } else {
    HistoryHtml {
      chain: server_config.chain,
      moves,
      next_page: more.then_some(page + 1),
      prev_page: page.checked_sub(1),
      subject,
    }
    .page(server_config)
    .into_response()
  }
}

pub(super) async fn address(
  server_config: Extension<Arc<ServerConfig>>,
  index: Extension<Arc<Index>>,
  Path(address): Path<Address<NetworkUnchecked>>,
  accept_json: AcceptJson,
) -> ServerResult {
  address_paginated(server_config, index, Path((address, 0)), accept_json).await
}

pub(super) async fn address_paginated(
  Extension(server_config): Extension<Arc<ServerConfig>>,
  Extension(index): Extension<Arc<Index>>,
  Path((address, page)): Path<(Address<NetworkUnchecked>, usize)>,
  AcceptJson(accept_json): AcceptJson,
) -> ServerResult {
  task::block_in_place(|| {
    require_history_index(&index)?;

    let address = address
      .require_network(server_config.chain.network())
      .map_err(|err| ServerError::BadRequest(err.to_string()))?;

    let history =
      index.get_script_pubkey_history_paginated(&address.script_pubkey(), PAGE_SIZE, page)?;

    Ok(respond(
      server_config,
      accept_json,
      HistorySubject::Address(address),
      page,
      history,
    ))
  })
}

pub(super) async fn block(
  server_config: Extension<Arc<ServerConfig>>,
  index: Extension<Arc<Index>>,
  Path(height): Path<u32>,
  accept_json: AcceptJson,
) -> ServerResult {
  block_paginated(server_config, index, Path((height, 0)), accept_json).await
}

pub(super) async fn block_paginated(
  Extension(server_config): Extension<Arc<ServerConfig>>,
  Extension(index): Extension<Arc<Index>>,
  Path((height, page)): Path<(u32, usize)>,
  AcceptJson(accept_json): AcceptJson,
) -> ServerResult {
  task::block_in_place(|| {
    require_history_index(&index)?;

    let (hash, moves, more) = index
      .get_block_history_paginated(height, PAGE_SIZE, page)?
      .ok_or_not_found(|| format!("block {height}"))?;

    Ok(if accept_json {
      Json(api::BlockInscriptionHistory {
        hash,
        height,
        more,
        moves,
        page,
      })
      .into_response()
    } else {
      respond(
        server_config,
        false,
        HistorySubject::Block(height),
        page,
        (moves, more),
      )
    })
  })
}

pub(super) async fn inscription(
  server_config: Extension<Arc<ServerConfig>>,
  index: Extension<Arc<Index>>,
  Path(inscription_id): Path<InscriptionId>,
  accept_json: AcceptJson,
) -> ServerResult {
  inscription_paginated(server_config, index, Path((inscription_id, 0)), accept_json).await
}

pub(super) async fn inscription_paginated(
  Extension(server_config): Extension<Arc<ServerConfig>>,
  Extension(index): Extension<Arc<Index>>,
  Path((inscription_id, page)): Path<(InscriptionId, usize)>,
  AcceptJson(accept_json): AcceptJson,
) -> ServerResult {
  task::block_in_place(|| {
    require_history_index(&index)?;

    let entry = index
      .get_inscription_entry(inscription_id)?
      .ok_or_not_found(|| format!("inscription {inscription_id}"))?;

    let history = index
      .get_inscription_history_paginated(inscription_id, PAGE_SIZE, page)?
      .ok_or_not_found(|| format!("inscription {inscription_id}"))?;

    Ok(respond(
      server_config,
      accept_json,
      HistorySubject::Inscription {
        id: inscription_id,
        number: entry.inscription_number,
      },
      page,
      history,
    ))
  })
}

pub(super) async fn transaction(
  server_config: Extension<Arc<ServerConfig>>,
  index: Extension<Arc<Index>>,
  Path(txid): Path<Txid>,
  accept_json: AcceptJson,
) -> ServerResult {
  transaction_paginated(server_config, index, Path((txid, 0)), accept_json).await
}

pub(super) async fn transaction_paginated(
  Extension(server_config): Extension<Arc<ServerConfig>>,
  Extension(index): Extension<Arc<Index>>,
  Path((txid, page)): Path<(Txid, usize)>,
  AcceptJson(accept_json): AcceptJson,
) -> ServerResult {
  task::block_in_place(|| {
    require_history_index(&index)?;

    let history = index.get_transaction_history_paginated(txid, PAGE_SIZE, page)?;

    Ok(respond(
      server_config,
      accept_json,
      HistorySubject::Transaction(txid),
      page,
      history,
    ))
  })
}
