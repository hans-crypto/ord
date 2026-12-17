//! Inscription history routes, served with `--index-inscription-history`.
//! They answer JSON only, as `/outputs/{address}` does.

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
  accept_json: bool,
  page: usize,
  (moves, more): (Vec<api::InscriptionMove>, bool),
) -> Response {
  if accept_json {
    Json(api::InscriptionHistory { more, moves, page }).into_response()
  } else {
    StatusCode::NOT_FOUND.into_response()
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

    Ok(respond(accept_json, page, history))
  })
}

pub(super) async fn inscription(
  index: Extension<Arc<Index>>,
  Path(inscription_id): Path<InscriptionId>,
  accept_json: AcceptJson,
) -> ServerResult {
  inscription_paginated(index, Path((inscription_id, 0)), accept_json).await
}

pub(super) async fn inscription_paginated(
  Extension(index): Extension<Arc<Index>>,
  Path((inscription_id, page)): Path<(InscriptionId, usize)>,
  AcceptJson(accept_json): AcceptJson,
) -> ServerResult {
  task::block_in_place(|| {
    require_history_index(&index)?;

    let history = index
      .get_inscription_history_paginated(inscription_id, PAGE_SIZE, page)?
      .ok_or_not_found(|| format!("inscription {inscription_id}"))?;

    Ok(respond(accept_json, page, history))
  })
}

pub(super) async fn transaction(
  index: Extension<Arc<Index>>,
  Path(txid): Path<Txid>,
  accept_json: AcceptJson,
) -> ServerResult {
  transaction_paginated(index, Path((txid, 0)), accept_json).await
}

pub(super) async fn transaction_paginated(
  Extension(index): Extension<Arc<Index>>,
  Path((txid, page)): Path<(Txid, usize)>,
  AcceptJson(accept_json): AcceptJson,
) -> ServerResult {
  task::block_in_place(|| {
    require_history_index(&index)?;

    let history = index.get_transaction_history_paginated(txid, PAGE_SIZE, page)?;

    Ok(respond(accept_json, page, history))
  })
}
