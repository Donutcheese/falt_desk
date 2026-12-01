//! docx 段 76「本地录波文件导入」的 HTTP 层契约回归。
//!
//! 覆盖：ASCII / 二进制两种 `.dat` 都能导入并读出样点、同一份文件重复导入不新增波形、
//! `.cfg` / `.dat` 不自洽时给出 `invalid_wave_import` + 机器码、多通道文件必须指定通道、
//! 只有 `waves.read` 的账号导入被拒。
//!
//! 解析细节在 `domain::comtrade_import` 里单测，这里只验证 HTTP 语义与落库效果。

use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("wave-import.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    let waves_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: Vec::new(),
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        waves_only,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    let request = match body {
        Some(body) => builder.body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes).to_string()})),
    )
}

const CFG_ONE: &str = "杨马线变电站,YM-01,1999\n8,1A,0D\n1,IA,A,,kV,1,0,0,-32767,32767,110,1,P\n50\n1\n1000000,8\n20/10/2026,23:41:05.123456\n20/10/2026,23:41:05.123456\nASCII\n1\n";
const DAT_ONE: &str = "1,0,0\n2,1,120\n3,2,-80\n4,3,32000\n5,4,-32000\n6,5,3\n7,6,4\n8,7,5\n";

const CFG_TWO_CHANNELS: &str = "杨马线变电站,YM-01,1999\n2,2A,0D\n1,IA,A,,A,1,0,0,-32767,32767,1,1,P\n2,IB,B,,A,1,0,0,-32767,32767,1,1,P\n50\n1\n1000,2\n20/10/2026,23:41:05\n20/10/2026,23:41:05\nASCII\n1\n";

const CFG_BINARY: &str = "杨马线变电站,YM-01,1999\n3,1A,0D\n1,IA,A,,A,1,0,0,-32767,32767,1,1,P\n50\n1\n5000,3\n20/10/2026,23:41:05\n20/10/2026,23:41:05\nBINARY\n1\n";

#[tokio::test]
async fn ascii_import_creates_wave_and_is_readable() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.admin,
        Some(json!({"cfg": CFG_ONE, "dat": DAT_ONE})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["imported"], json!(true));
    assert_eq!(body["station"], json!("杨马线变电站"));
    assert_eq!(body["device_id"], json!("YM-01"));
    assert_eq!(body["profile"], json!("comtrade-1999"));
    assert_eq!(body["encoding"], json!("comtrade-ascii"));
    assert_eq!(body["sample_count"], json!(8));
    assert_eq!(body["channel"]["name"], json!("IA"));
    assert_eq!(body["channel"]["unit"], json!("kV"));
    assert_eq!(
        body["samples_preview"],
        json!([0, 120, -80, 32000, -32000, 3, 4, 5])
    );
    assert_eq!(body["quality"]["verdict"], json!("ok"));
    assert!(body["caliber"]
        .as_str()
        .unwrap()
        .contains("COMTRADE（IEEE C37.111-1999/1991）"));
    let wave_id = body["wave_id"].as_str().unwrap().to_string();

    let (status, detail) = send(
        harness.app.clone(),
        "GET",
        &format!("/api/v2/waves/{wave_id}"),
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["wave_kind"], json!("comtrade-import"));
    assert_eq!(detail["integrity"], json!("imported"));
    assert_eq!(detail["packet_type"], json!(0));
    assert_eq!(detail["sample_count"], json!(8));

    // 单点接口一次只给一个样点，整段用 /window 的包络看范围与首尾。
    let (status, point) = send(
        harness.app.clone(),
        "GET",
        &format!("/api/v2/waves/{wave_id}/samples?index=3"),
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{point}");
    assert_eq!(point["raw_value"], json!(32000), "{point}");

    let (status, window) = send(
        harness.app.clone(),
        "GET",
        &format!("/api/v2/waves/{wave_id}/window?start_sample=0&end_sample_exclusive=8&max_bins=8"),
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{window}");
    assert_eq!(window["start_sample"], json!(0));
    assert_eq!(window["end_sample_exclusive"], json!(8));
    let bins = window["bins"].as_array().unwrap();
    let min = bins.iter().map(|bin| bin["min"].as_i64().unwrap()).min().unwrap();
    let max = bins.iter().map(|bin| bin["max"].as_i64().unwrap()).max().unwrap();
    assert_eq!((min, max), (-32000, 32000), "{window}");

    let (status, quality) = send(
        harness.app,
        "GET",
        &format!("/api/v2/waves/{wave_id}/quality"),
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quality}");
    assert_eq!(quality["verdict"], json!("ok"), "{quality}");
    assert_eq!(quality["checked"], json!(8), "{quality}");
}

#[tokio::test]
async fn same_file_twice_does_not_duplicate_the_wave() {
    let harness = harness().await;
    let payload = json!({"cfg": CFG_ONE, "dat": DAT_ONE});
    let (status, first) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.admin,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (status, second) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.admin,
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    assert_eq!(second["wave_id"], first["wave_id"]);
    assert_eq!(second["digest"], first["digest"]);

    let (status, list) = send(
        harness.app,
        "GET",
        "/api/v2/waves?limit=10",
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], json!(1), "{list}");
}

#[tokio::test]
async fn binary_dat_imports_as_raw_codes() {
    let harness = harness().await;
    let mut hex = String::new();
    for (index, value) in [7_i16, -9, 300].iter().enumerate() {
        let mut record = Vec::new();
        record.extend_from_slice(&(index as u32).to_le_bytes());
        record.extend_from_slice(&(index as u32 * 200).to_le_bytes());
        record.extend_from_slice(&value.to_le_bytes());
        for byte in record {
            hex.push_str(&format!("{byte:02X}"));
        }
    }
    let (status, body) = send(
        harness.app,
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.admin,
        Some(json!({"cfg": CFG_BINARY, "dat_hex": hex})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["encoding"], json!("comtrade-binary16"));
    assert_eq!(body["sample_count"], json!(3));
    assert_eq!(body["samples_preview"], json!([7, -9, 300]));
    assert!(body["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| warning.as_str().unwrap().contains("未标定码值")));
}

#[tokio::test]
async fn multi_channel_file_needs_an_explicit_channel() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.admin,
        Some(json!({"cfg": CFG_TWO_CHANNELS, "dat": "1,0,10,20\n2,1,11,21\n"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("invalid_wave_import"));
    assert_eq!(body["details"]["reason"], json!("multi_channel"));

    let (status, body) = send(
        harness.app,
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.admin,
        Some(json!({
            "cfg": CFG_TWO_CHANNELS,
            "dat": "1,0,10,20\n2,1,11,21\n",
            "channel": "IB"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["channel"]["name"], json!("IB"));
    assert_eq!(body["samples_preview"], json!([20, 21]));
}

#[tokio::test]
async fn inconsistent_files_report_machine_codes() {
    let harness = harness().await;
    let cases: Vec<(Value, &str)> = vec![
        (json!({"cfg": "只有一行", "dat": "1,0,0\n"}), "bad_cfg"),
        (
            json!({"cfg": CFG_ONE, "dat": "1,0,0\n2,1,1\n"}),
            "sample_count_mismatch",
        ),
        (
            json!({"cfg": CFG_ONE, "dat_hex": "0000"}),
            "dat_format_mismatch",
        ),
        (
            json!({"cfg": CFG_ONE, "dat": "1,0,abc\n"}),
            "bad_dat",
        ),
        (json!({"cfg": CFG_ONE}), "bad_dat"),
    ];
    for (payload, reason) in cases {
        let (status, body) = send(
            harness.app.clone(),
            "POST",
            "/api/v2/waves/comtrade-imports",
            &harness.admin,
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload} => {body}");
        assert_eq!(body["code"], json!("invalid_wave_import"), "{payload} => {body}");
        assert_eq!(
            body["details"]["reason"],
            json!(reason),
            "{payload} => {body}"
        );
    }
}

#[tokio::test]
async fn import_requires_waves_import_permission() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app,
        "POST",
        "/api/v2/waves/comtrade-imports",
        &harness.waves_only,
        Some(json!({"cfg": CFG_ONE, "dat": DAT_ONE})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], json!("forbidden"));
}
