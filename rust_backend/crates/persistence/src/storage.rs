//! 平台存储 trait（§14.4）：`Store` 通过 SQLx 支持 SQLite 与 MariaDB。

use std::future::Future;

use domain::Principal;

use crate::{AutoCreateAdminResult, ChangePasswordError, Store, StoreResult};

/// 用户与凭据持久化抽象；会话不在此 trait（§14.3 进程内存）。
pub trait PlatformStorage {
    fn count_enabled_admins(&self) -> impl Future<Output = StoreResult<i64>> + Send;

    fn try_auto_create_default_admin(
        &self,
        password: &str,
    ) -> impl Future<Output = StoreResult<AutoCreateAdminResult>> + Send;

    fn reset_admin_password(&self, password: &str) -> impl Future<Output = StoreResult<i64>> + Send;

    fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> impl Future<Output = StoreResult<Option<Principal>>> + Send;

    fn change_password(
        &self,
        user_id: i64,
        old_password: &str,
        new_password: &str,
    ) -> impl Future<Output = Result<(), ChangePasswordError>> + Send;
}

impl PlatformStorage for Store {
    async fn count_enabled_admins(&self) -> StoreResult<i64> {
        Store::count_enabled_admins(self).await
    }

    async fn try_auto_create_default_admin(
        &self,
        password: &str,
    ) -> StoreResult<AutoCreateAdminResult> {
        Store::try_auto_create_default_admin(self, password).await
    }

    async fn reset_admin_password(&self, password: &str) -> StoreResult<i64> {
        Store::reset_admin_password(self, password).await
    }

    async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> StoreResult<Option<Principal>> {
        Store::authenticate(self, username, password).await
    }

    async fn change_password(
        &self,
        user_id: i64,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), ChangePasswordError> {
        Store::change_password(self, user_id, old_password, new_password).await
    }
}
