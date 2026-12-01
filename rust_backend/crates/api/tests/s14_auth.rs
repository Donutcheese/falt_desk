use api::session_principal_v2;
use api::default_admin::DEFAULT_ADMIN_PASSWORD;
use api::platform_log::PlatformLogWriter;
use api::session_store::SessionStore;
use api::AppState;
use axum::http::{HeaderMap, StatusCode};
use persistence::{AutoCreateAdminResult, Store};
use tempfile::NamedTempFile;

#[tokio::test]
async fn auto_create_admin_uses_default_constant() {
    let file = NamedTempFile::new().unwrap();
    let path = file.path().to_path_buf();
    std::mem::forget(file);
    let store = Store::connect(&path).await.unwrap();
    assert_eq!(
        store
            .try_auto_create_default_admin(DEFAULT_ADMIN_PASSWORD)
            .await
            .unwrap(),
        AutoCreateAdminResult::Created
    );
    let principal = store
        .authenticate("admin", DEFAULT_ADMIN_PASSWORD)
        .await
        .unwrap()
        .expect("admin 可登录");
    assert_eq!(principal.subject, "admin");
}

#[tokio::test]
async fn disabled_user_session_returns_unauthorized() {
    let file = NamedTempFile::new().unwrap();
    let path = file.path().to_path_buf();
    std::mem::forget(file);
    let store = Store::connect(&path).await.unwrap();
    store
        .bootstrap_admin("operator1", DEFAULT_ADMIN_PASSWORD)
        .await
        .unwrap();
    let principal = store
        .authenticate("operator1", DEFAULT_ADMIN_PASSWORD)
        .await
        .unwrap()
        .expect("用户可登录");
    let user_id = principal.user_id.expect("user_id");
    let sessions = SessionStore::new();
    let token = sessions.issue_session(principal).unwrap();
    let platform_log = PlatformLogWriter::open(&path).unwrap();
    let state = AppState::from_env(store, &path, platform_log).with_session_store(sessions);
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {token}").parse().expect("header"),
    );
    let ok = session_principal_v2(&state, &headers)
        .await
        .expect("启用用户应通过会话校验");
    assert_eq!(ok.subject, "operator1");

    state.store.set_user_disabled(user_id).await.unwrap();
    let denied = session_principal_v2(&state, &headers).await;
    assert!(denied.is_err());
    let response = denied.err().unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
