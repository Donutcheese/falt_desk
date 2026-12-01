//! 轮 54：用户与角色维护（V2 账号管理）的落库行为。
//!
//! 这些东西不写库就无法验收：口令必须是 Argon2 哈希、降级/停用最后一个管理员必须被挡、
//! 停用后旧会话立即失效（会话解析每请求查 `is_user_enabled`）、列表永远不带哈希。

use persistence::{Store, UserAccountError};

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("users.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    (dir, store)
}

#[tokio::test]
async fn create_list_and_authenticate_new_account() {
    let (_dir, store) = store().await;

    let created = store
        .create_user("zhangsan", "changeme1", "operator")
        .await
        .unwrap();
    assert_eq!(created.username, "zhangsan");
    assert_eq!(created.role, "operator");
    assert!(!created.disabled);

    let items = store.list_users().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].username, "admin");
    assert_eq!(items[1].username, "zhangsan");
    // 列表里只有账号字段，没有口令哈希。
    let debug = format!("{items:?}");
    assert!(!debug.contains("$argon2"), "列表不该带出口令哈希");

    let principal = store
        .authenticate("zhangsan", "changeme1")
        .await
        .unwrap()
        .expect("新账号应能登录");
    assert!(principal.permissions.contains(&"faults.read".to_string()));
    assert!(!principal.permissions.contains(&"admin.users.manage".to_string()));
    assert!(store
        .authenticate("zhangsan", "wrong-password")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn rejects_bad_input_with_machine_readable_errors() {
    let (_dir, store) = store().await;

    assert!(matches!(
        store.create_user("ab", "changeme1", "operator").await,
        Err(UserAccountError::InvalidUsername)
    ));
    assert!(matches!(
        store.create_user("bad name", "changeme1", "operator").await,
        Err(UserAccountError::InvalidUsername)
    ));
    assert!(matches!(
        store.create_user("lisi", "short", "operator").await,
        Err(UserAccountError::WeakPassword)
    ));
    assert!(matches!(
        store.create_user("lisi", "changeme1", "root").await,
        Err(UserAccountError::InvalidRole(_))
    ));
    assert!(matches!(
        store.create_user("lisi", "changeme1", "gateway").await,
        Err(UserAccountError::InvalidRole(_))
    ));

    store
        .create_user("lisi", "changeme1", "viewer")
        .await
        .unwrap();
    assert!(matches!(
        store.create_user("lisi", "changeme1", "viewer").await,
        Err(UserAccountError::UsernameTaken(_))
    ));
}

#[tokio::test]
async fn update_role_and_disable_blocks_login() {
    let (_dir, store) = store().await;
    let user = store
        .create_user("wangwu", "changeme1", "viewer")
        .await
        .unwrap();

    let updated = store.update_user_role(user.id, "operator").await.unwrap();
    assert_eq!(updated.role, "operator");

    store.set_user_disabled_state(user.id, true).await.unwrap();
    let after = store.user_account(user.id).await.unwrap().unwrap();
    assert!(after.disabled);
    assert!(store
        .authenticate("wangwu", "changeme1")
        .await
        .unwrap()
        .is_none());
    assert!(!store.is_user_enabled(user.id).await.unwrap());

    store.set_user_disabled_state(user.id, false).await.unwrap();
    assert!(store.is_user_enabled(user.id).await.unwrap());
    assert!(store
        .authenticate("wangwu", "changeme1")
        .await
        .unwrap()
        .is_some());

    assert!(matches!(
        store.update_user_role(9999, "operator").await,
        Err(UserAccountError::UserMissing(9999))
    ));
    assert!(matches!(
        store
            .set_user_disabled_state(9999, true)
            .await,
        Err(UserAccountError::UserMissing(9999))
    ));
}

#[tokio::test]
async fn reset_password_replaces_hash_and_keeps_old_one_invalid() {
    let (_dir, store) = store().await;
    let user = store
        .create_user("zhaoliu", "changeme1", "operator")
        .await
        .unwrap();

    store.reset_user_password(user.id, "newpass123").await.unwrap();
    assert!(store
        .authenticate("zhaoliu", "changeme1")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .authenticate("zhaoliu", "newpass123")
        .await
        .unwrap()
        .is_some());

    assert!(matches!(
        store.reset_user_password(user.id, "short").await,
        Err(UserAccountError::WeakPassword)
    ));
    assert!(matches!(
        store.reset_user_password(9999, "newpass123").await,
        Err(UserAccountError::UserMissing(9999))
    ));
}

#[tokio::test]
async fn enabled_admin_count_tracks_role_and_disabled() {
    let (_dir, store) = store().await;
    assert_eq!(store.count_enabled_admin_accounts().await.unwrap(), 1);

    let second = store
        .create_user("admin2", "changeme1", "admin")
        .await
        .unwrap();
    assert_eq!(store.count_enabled_admin_accounts().await.unwrap(), 2);

    store.set_user_disabled_state(second.id, true).await.unwrap();
    assert_eq!(store.count_enabled_admin_accounts().await.unwrap(), 1);

    store.update_user_role(second.id, "viewer").await.unwrap();
    store.set_user_disabled_state(second.id, false).await.unwrap();
    assert_eq!(store.count_enabled_admin_accounts().await.unwrap(), 1);
}
