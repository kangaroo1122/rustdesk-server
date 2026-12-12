use super::*;
use serde_derive::Deserialize;

#[derive(Deserialize)]
struct RegistryRequest {
    operation: String,
    page: Option<u32>,
    page_size: Option<u32>,
    keyword: Option<String>,
    id: Option<String>,
    uuid: Option<String>,
    public_key_fingerprint: Option<String>,
    #[serde(default)]
    force: bool,
}

fn registry_success<T: serde::Serialize>(data: T) -> String {
    serde_json::json!({
        "version": 1,
        "success": true,
        "data": data,
    })
    .to_string()
}

pub(super) fn registry_error(code: &str, message: &str) -> String {
    serde_json::json!({
        "version": 1,
        "success": false,
        "error": {
            "code": code,
            "message": message,
        },
    })
    .to_string()
}

fn valid_registry_id(id: Option<String>) -> Option<String> {
    id.filter(|value| {
        !value.is_empty()
            && value.len() <= 100
            && !value.chars().any(|character| character.is_control())
    })
}

impl RendezvousServer {
    pub(super) async fn check_registry_cmd(&self, payload: Option<&str>) -> String {
        let Some(payload) = payload else {
            return registry_error("INVALID_REQUEST", "Missing registry request");
        };
        let decoded = match base64::decode_config(payload, base64::URL_SAFE_NO_PAD) {
            Ok(decoded) => decoded,
            Err(_) => return registry_error("INVALID_REQUEST", "Invalid registry request"),
        };
        let request = match serde_json::from_slice::<RegistryRequest>(&decoded) {
            Ok(request) => request,
            Err(_) => return registry_error("INVALID_REQUEST", "Invalid registry request"),
        };
        match request.operation.as_str() {
            "list" => {
                let page = request.page.unwrap_or(1);
                let page_size = request.page_size.unwrap_or(50);
                let keyword = request.keyword.unwrap_or_default();
                if page == 0 || page_size == 0 || page_size > 100 {
                    return registry_error("INVALID_PAGE_SIZE", "Invalid pagination");
                }
                if keyword.chars().count() > 100 {
                    return registry_error("INVALID_REQUEST", "Keyword is too long");
                }
                match self.pm.list_registry_peers(page, page_size, &keyword).await {
                    Ok(data) => registry_success(data),
                    Err(err) => {
                        log::error!("Failed to list registry peers: {err}");
                        registry_error("DATABASE_ERROR", "Registry query failed")
                    }
                }
            }
            "detail" => {
                let Some(id) = valid_registry_id(request.id) else {
                    return registry_error("INVALID_REQUEST", "Invalid peer ID");
                };
                match self.pm.registry_peer_detail(&id).await {
                    Ok(Some(data)) => registry_success(data),
                    Ok(None) => registry_error("PEER_NOT_FOUND", "Peer not found"),
                    Err(err) => {
                        log::error!("Failed to query registry peer: {err}");
                        registry_error("DATABASE_ERROR", "Registry query failed")
                    }
                }
            }
            "stats" => match self.pm.registry_stats().await {
                Ok(data) => registry_success(data),
                Err(err) => {
                    log::error!("Failed to query registry stats: {err}");
                    registry_error("DATABASE_ERROR", "Registry query failed")
                }
            },
            "delete" => {
                let Some(id) = valid_registry_id(request.id) else {
                    return registry_error("INVALID_REQUEST", "Invalid peer ID");
                };
                let Some(uuid) = request.uuid.and_then(|value| base64::decode(value).ok()) else {
                    return registry_error("INVALID_REQUEST", "Invalid peer identity");
                };
                let Some(fingerprint) = request.public_key_fingerprint else {
                    return registry_error("INVALID_REQUEST", "Invalid peer identity");
                };
                match self
                    .pm
                    .delete_registry_peer(&id, &uuid, &fingerprint, request.force)
                    .await
                {
                    Ok(()) => registry_success(serde_json::json!({ "id": id })),
                    Err(RegistryDeleteError::NotFound) => {
                        registry_error("PEER_NOT_FOUND", "Peer not found")
                    }
                    Err(RegistryDeleteError::IdentityMismatch) => registry_error(
                        "PEER_IDENTITY_CHANGED",
                        "Peer identity changed; refresh and try again",
                    ),
                    Err(RegistryDeleteError::RecentlyActive) => registry_error(
                        "PEER_RECENTLY_ACTIVE",
                        "Peer registered recently; force is required",
                    ),
                    Err(RegistryDeleteError::Database) => {
                        registry_error("DATABASE_ERROR", "Registry delete failed")
                    }
                }
            }
            _ => registry_error("INVALID_REQUEST", "Unsupported registry operation"),
        }
    }
}
