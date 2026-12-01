//! docx 段 76「本地录波文件导入」的契约回归（`POST /api/v2/waves/imports`）。
//!
//! 覆盖：`.all` 上传字节 202 排队并解码成功、`Idempotency-Key` 必填与冲突、
//! `byte_length`/摘要/扩展名对账、CSV 表格导入、未登录 401 与缺权限 403、
//! `GET /api/v2/jobs/{id}` 的 `JobSnapshot` 形状。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    state: AppState,
    app: axum::Router,
    admin: String,
    imports_read_only: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("wave-imports.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = principal.user_id;
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    // 只给读权限的账号：导入要 waves.import，必须 403。
    let imports_read_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: Vec::new(),
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    let app = router(state.clone());
    Harness {
        state,
        app,
        admin,
        imports_read_only,
    }
}

fn encode_base64(input: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 造一段测试用 `.all`：头部 16 个字段（末字段后有一个空格再换行），
/// 负载按 12 位打包（每点 6 字节，低 4 位在前字节、高 8 位在后字节）。
fn synthetic_all(values: &[(i32, i32, i32)]) -> Vec<u8> {
    let mut bytes =
        b"20 1 2014 1 27 2 3 18 360545.44 624.98694 0 0 3 0.62 0.82 0.98 \r\n".to_vec();
    for (a, b, c) in values {
        for value in [a, b, c] {
            let raw = (*value + 0x800) as u16;
            bytes.push((raw & 0x0F) as u8);
            bytes.push((raw >> 4) as u8);
        }
    }
    bytes
}

fn import_body(format: &str, filename: &str, bytes: &[u8], extra: Value) -> Value {
    let mut body = json!({
        "format": format,
        "filename": filename,
        "content_sha256": persistence::sha256_hex(bytes),
        "byte_length": bytes.len(),
        "content_base64": encode_base64(bytes),
    });
    if let (Some(target), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    body
}

async fn post_import(
    harness: &Harness,
    token: &str,
    idempotency: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v2/waves/imports")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"));
    if let Some(key) = idempotency {
        request = request.header("idempotency-key", key);
    }
    let response = harness
        .app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, value)
}

async fn get_job(harness: &Harness, token: &str, job_id: &str) -> Value {
    let response = harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v2/jobs/{job_id}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

/// 轮询到终态（导入是后台任务，202 之后要等它跑完）。
async fn wait_terminal(harness: &Harness, token: &str, job_id: &str) -> Value {
    for _ in 0..200 {
        let snapshot = get_job(harness, token, job_id).await;
        let status = snapshot["status"].as_str().unwrap_or_default();
        if status == "succeeded" || status == "failed" {
            return snapshot;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("导入任务 4 秒内没有到终态");
}

#[tokio::test]
async fn all文件排队后解码出三相样点与采样率() {
    let harness = harness().await;
    let bytes = synthetic_all(&[(26, -23, -5), (25, -23, -5)]);
    let body = import_body("all", "m0001.all", &bytes, json!({}));
    let (status, queued) = post_import(&harness, &harness.admin, Some("all-1"), &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "排队失败：{queued}");
    assert_eq!(queued["job_type"], "import");
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["progress"], 0);
    // 契约：import 任务的 request 在快照里为 null。
    assert!(queued["request"].is_null());

    let job_id = queued["job_id"].as_str().unwrap().to_string();
    let done = wait_terminal(&harness, &harness.admin, &job_id).await;
    assert_eq!(done["status"], "succeeded", "任务失败：{done}");
    assert_eq!(done["progress"], 100);
    assert!(done["started_at"].is_string());
    assert!(done["finished_at"].is_string());
    let result = &done["result"];
    assert_eq!(result["format"], "all");
    assert_eq!(result["channel_ids"], json!(["A", "B", "C"]));
    // 2 点 + 150 点补零。
    assert_eq!(result["sample_count"], 152);
    assert_eq!(result["sample_rate_hz"], 624_987.0);
    assert_eq!(result["sample_rate_source"], "all-header-gps-frequency");
    assert_eq!(result["encoding"], "all-packed12-abc");
    assert_eq!(result["padding_points"], 150);
    assert_eq!(result["clock_text"], "2014-01-27 02:03:18");

    // 波形真的落库了：样点接口能读到三个通道。
    let wave_id = result["wave_id"].as_str().unwrap();
    let response = harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v2/waves/{wave_id}/samples"))
                .header("authorization", format!("Bearer {}", harness.admin))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let stored = harness.state.store.get_wave(wave_id).await.unwrap().unwrap();
    assert_eq!(stored.channel_count, 3);
    assert_eq!(stored.sample_count, 152);
    assert_eq!(stored.integrity, "imported");
}

#[tokio::test]
async fn 幂等键必填且不同字节复用同一键返回冲突() {
    let harness = harness().await;
    let first = import_body("all", "m0001.all", &synthetic_all(&[(1, 2, 3)]), json!({}));
    let (status, payload) = post_import(&harness, &harness.admin, None, &first).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["code"], "idempotency_required");

    let (status, queued) = post_import(&harness, &harness.admin, Some("same-key"), &first).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
    let other = import_body("all", "m0002.all", &synthetic_all(&[(4, 5, 6)]), json!({}));
    let (status, payload) = post_import(&harness, &harness.admin, Some("same-key"), &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(payload["code"], "idempotency_conflict");

    // 同一个键 + 同内容：返回同一个任务，不新建。
    let (status, again) = post_import(&harness, &harness.admin, Some("same-key"), &first).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(again["job_id"], queued["job_id"]);
}

#[tokio::test]
async fn 字节长度摘要与扩展名逐项对账() {
    let harness = harness().await;
    let bytes = synthetic_all(&[(1, 2, 3)]);
    let mut body = import_body("all", "m0001.all", &bytes, json!({}));

    let mut wrong_length = body.clone();
    wrong_length["byte_length"] = json!(bytes.len() + 1);
    let (status, payload) = post_import(&harness, &harness.admin, Some("k1"), &wrong_length).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["code"], "byte_length_mismatch");

    let mut wrong_digest = body.clone();
    wrong_digest["content_sha256"] = json!("0".repeat(64));
    let (status, payload) = post_import(&harness, &harness.admin, Some("k2"), &wrong_digest).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["code"], "content_digest_mismatch");

    body["filename"] = json!("m0001.csv");
    let (status, payload) = post_import(&harness, &harness.admin, Some("k3"), &body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["code"], "filename_mismatch");

    let bad_format = import_body("mp3", "x.mp3", &bytes, json!({}));
    let (status, payload) = post_import(&harness, &harness.admin, Some("k4"), &bad_format).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["code"], "unsupported_format");
}

#[tokio::test]
async fn csv表格导入按声明列取通道() {
    let harness = harness().await;
    let text = "time,a,b,c\n0,26,-23,-5\n1,25,-23,-5\n";
    let extra = json!({
        "delimiter": "comma",
        "has_header": true,
        "sample_rate_hz": 1000,
        "unit": "code",
        "time_column": "time",
        "channels": [
            {"column": "a", "channel_id": "IA"},
            {"column": "b", "channel_id": "IB"},
            {"column": "c", "channel_id": "IC"}
        ]
    });
    let body = import_body("csv", "sample.csv", text.as_bytes(), extra);
    let (status, queued) = post_import(&harness, &harness.admin, Some("csv-1"), &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
    let job_id = queued["job_id"].as_str().unwrap().to_string();
    let done = wait_terminal(&harness, &harness.admin, &job_id).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let result = &done["result"];
    assert_eq!(result["channel_ids"], json!(["IA", "IB", "IC"]));
    assert_eq!(result["sample_count"], 2);
    assert_eq!(result["sample_rate_hz"], 1000.0);
    assert_eq!(result["sample_rate_source"], "request");
    assert_eq!(result["values_were_integral"], true);
    assert_eq!(result["encoding"], "csv-code");
    // 文本表格不加 150 点补零。
    assert_eq!(result["padding_points"], 0);
}

#[tokio::test]
async fn 未登录401与缺权限403() {
    let harness = harness().await;
    let body = import_body("all", "m0001.all", &synthetic_all(&[(1, 2, 3)]), json!({}));
    let anonymous = harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/waves/imports")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let (status, payload) =
        post_import(&harness, &harness.imports_read_only, Some("no-perm"), &body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{payload}");
    assert_eq!(payload["code"], "forbidden");
}
