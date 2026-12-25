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

    let (moves, more) =
      index.get_moves_by_script_pubkey_paginated(&address.script_pubkey(), PAGE_SIZE, page)?;

    Ok(if accept_json {
      Json(api::InscriptionHistory { more, moves, page }).into_response()
    } else {
      HistoryHtml {
        moves: InscriptionMovesHtml {
          moves,
          show_inscription: true,
          txid: None,
        },
        next_page: more.then_some(page + 1),
        path: format!("/address/{address}"),
        prev_page: page.checked_sub(1),
        subject: format!("Address {address}"),
      }
      .page(server_config)
      .into_response()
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

    let (moves, more) =
      index.get_moves_by_sequence_number_paginated(entry.sequence_number, PAGE_SIZE, page)?;

    Ok(if accept_json {
      Json(api::InscriptionHistory { more, moves, page }).into_response()
    } else {
      HistoryHtml {
        moves: InscriptionMovesHtml { moves, ..default() },
        next_page: more.then_some(page + 1),
        path: format!("/inscription/{inscription_id}"),
        prev_page: page.checked_sub(1),
        subject: format!("Inscription {}", entry.inscription_number),
      }
      .page(server_config)
      .into_response()
    })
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

    let (moves, more) = index.get_moves_by_transaction_id_paginated(txid, PAGE_SIZE, page)?;

    Ok(if accept_json {
      Json(api::InscriptionHistory { more, moves, page }).into_response()
    } else {
      HistoryHtml {
        moves: InscriptionMovesHtml {
          moves,
          show_inscription: true,
          txid: Some(txid),
        },
        next_page: more.then_some(page + 1),
        path: format!("/tx/{txid}"),
        prev_page: page.checked_sub(1),
        subject: format!("Transaction {txid}"),
      }
      .page(server_config)
      .into_response()
    })
  })
}
