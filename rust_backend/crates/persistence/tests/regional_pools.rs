//! 地区连接池：并发首次打开不能冲破上限，配置版本变化时不能把旧池交给新请求。

use std::future::Future;
use std::sync::Arc;

use persistence::regional_pools::{PoolTarget, RegionalPoolRegistry};
use persistence::{ProvisionConfig, Store};

fn target(dir: &std::path::Path, name: &str, revision: i64) -> PoolTarget {
    let path = dir.join(format!("{name}.sqlite"));
    PoolTarget {
        database_id: name.into(),
        config_revision: revision,
        database_name: path.to_string_lossy().into_owned(),
        use_management: false,
    }
}

#[tokio::test]
async fn pool_cap_and_revision_do_not_lend_a_busy_pool() {
    let dir = tempfile::tempdir().unwrap();
    let management = Store::connect(&dir.path().join("management.sqlite")).await.unwrap();
    let registry = Arc::new(RegionalPoolRegistry::with_limits(
        management,
        ProvisionConfig::unavailable(),
        1,
        1,
    ));
    let left = registry.clone();
    let right = registry.clone();
    let (opened_a, opened_b) = tokio::join!(
        left.checkout(target(dir.path(), "region-a", 1)),
        right.checkout(target(dir.path(), "region-b", 1)),
    );
    let held = i32::from(opened_a.is_ok()) + i32::from(opened_b.is_ok());
    assert_eq!(held, 1, "上限为 1 时不能同时持有两个地区池");
    drop(opened_a);
    drop(opened_b);

    let registry = RegionalPoolRegistry::with_limits(
        Store::connect(&dir.path().join("management-2.sqlite")).await.unwrap(),
        ProvisionConfig::unavailable(),
        1,
        1,
    );
    let held_a = registry.checkout(target(dir.path(), "region-a", 1)).await.unwrap();
    let changed = registry.checkout(target(dir.path(), "region-a", 2)).await;
    assert!(changed.is_err(), "在途旧版本不能借给新的配置请求");
    drop(held_a);
    let refreshed = registry.checkout(target(dir.path(), "region-a", 2)).await;
    assert!(refreshed.is_ok(), "旧借出释放后应按新版本打开");
}

#[tokio::test]
async fn cancelled_first_open_releases_the_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let management = Store::connect(&dir.path().join("management.sqlite")).await.unwrap();
    let registry = RegionalPoolRegistry::with_limits(management, ProvisionConfig::unavailable(), 1, 1);
    let target_a = target(dir.path(), "region-a", 1);
    let mut opened = Box::pin(registry.checkout(target_a.clone()));
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(
        opened.as_mut().poll(&mut context).is_pending(),
        "首次打开必须停在预留之后，测试才能覆盖取消"
    );
    drop(opened);
    let retried = registry.checkout(target_a).await;
    assert!(retried.is_ok(), "取消后的同一地区必须能重新打开: {}", retried.as_ref().err().map(|e| e.as_str()).unwrap_or(""));
    drop(retried);
    let other = registry.checkout(target(dir.path(), "region-b", 1)).await;
    assert!(other.is_ok(), "取消后的名额必须能给其他地区");
}
