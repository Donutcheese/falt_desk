//! §14.3：进程内存会话 + 启动 epoch；无 TTL。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use domain::Principal;
use persistence::{sha256_hex, StoreResult};
use uuid::Uuid;

#[derive(Clone)]
pub struct SessionStore {
    epoch: u64,
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    by_token_hash: HashMap<String, SessionRecord>,
}

#[derive(Clone)]
struct SessionRecord {
    user_id: i64,
    principal: Principal,
}

impl SessionStore {
    pub fn new() -> Self {
        Self {
            epoch: Uuid::new_v4().as_u128() as u64 ^ std::process::id() as u64,
            inner: Arc::new(Mutex::new(Inner {
                by_token_hash: HashMap::new(),
            })),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn issue_session(&self, principal: Principal) -> StoreResult<String> {
        let user_id = principal.user_id.ok_or_else(|| {
            persistence::StoreError::Message("会话用户 id 缺失".into())
        })?;
        let token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
        let token_hash = sha256_hex(token.as_bytes());
        let mut guard = self.inner.lock().map_err(|_| {
            persistence::StoreError::Message("会话锁中毒".into())
        })?;
        guard.by_token_hash.insert(
            token_hash,
            SessionRecord {
                user_id,
                principal,
            },
        );
        Ok(token)
    }

    pub fn principal_for_token(&self, token: &str) -> Option<Principal> {
        let token_hash = sha256_hex(token.as_bytes());
        let guard = self.inner.lock().ok()?;
        guard.by_token_hash.get(&token_hash).map(|r| r.principal.clone())
    }

    pub fn logout(&self, token: &str) {
        let token_hash = sha256_hex(token.as_bytes());
        if let Ok(mut guard) = self.inner.lock() {
            guard.by_token_hash.remove(&token_hash);
        }
    }

    /// 该用户除 `keep_token` 外全部移除（改密保留当前会话）。
    pub fn revoke_user_except(&self, user_id: i64, keep_token: Option<&str>) {
        let keep_hash = keep_token.map(|t| sha256_hex(t.as_bytes()));
        if let Ok(mut guard) = self.inner.lock() {
            guard.by_token_hash.retain(|hash, record| {
                record.user_id != user_id
                    || keep_hash.as_ref().is_some_and(|k| k == hash)
            });
        }
    }

    /// 该用户全部会话移除（bootstrap 重置等）。
    pub fn revoke_all_for_user(&self, user_id: i64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard
                .by_token_hash
                .retain(|_, record| record.user_id != user_id);
        }
    }
}
