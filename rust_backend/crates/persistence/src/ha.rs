//! docx 817 段 13「后期需要考虑双机的主从备份」与段 237「后期支持主备切换」的租约存储。
//!
//! 设计口径（和界面、健康视图、文档里的说法保持一致）：
//!
//! - 租约只有**一行**（`lease_id = 'primary'`），放在数据库里而不是进程内存里，
//!   所以同一套数据库上的多个 API 实例看到的是同一个持有者；
//! - 争抢用一条带条件的 `UPDATE` 完成，条件里同时看「当前持有者」和「心跳是否过期」，
//!   并顺带把 `epoch` 加一：`epoch` 是围栏令牌，换主之后旧主的续约条件（持有者=自己）必然失败；
//! - 心跳存**毫秒整数**，过期判定只做整数比较，不受时区与字符串格式影响；
//! - 主动交接（`ha_handover`）只允许当前持有者发起：先把持有者改成目标节点、心跳清零、`epoch` 加一，
//!   目标节点下一次循环就能立即接管；发起方随后自行降为备机。
//!
//! 这里只做「谁持有租约」这件事，不做数据库复制。跨主机的主从复制属于数据库侧能力，
//! 平台账号无权配置，界面上仍按 `unknown` 如实标注（见 `Store::ha_status`）。

use sqlx::Row;

use crate::{read_optional_text, Store, StoreError, StoreResult};

/// 租约读写口径，随接口一起返回给调用方，避免把「租约」误读成数据库复制或 VIP 漂移。
pub const HA_LEASE_CALIBER: &str = "租约是数据库里的单行记录：持有者通过周期性心跳维持主角色，\
心跳超过 TTL 未刷新即视为主机失联，备用实例在下一轮循环里抢到租约并接管；\
epoch 是围栏令牌，每次换主持久化加一，旧主的续约条件（持有者=自己）因此必然失败。\
租约只解决「谁是主」，不解决数据库复制与客户端地址切换，这两项仍按前置条件清单如实标注。";

/// 租约当前状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaLease {
    /// 当前持有者节点标识；`None` 表示无人持有（首次启动或主动交出后尚未被接管）。
    pub holder_node: Option<String>,
    /// 围栏令牌：每次换主加一。
    pub epoch: i64,
    /// 最近一次心跳（毫秒时间戳）；0 表示从未心跳。
    pub heartbeat_ms: i64,
    /// 最近一次接管时间（毫秒时间戳）；0 表示从未接管。
    pub promoted_ms: i64,
    /// 最近一次状态更新时间（毫秒时间戳）。
    pub updated_ms: i64,
}

impl HaLease {
    /// 租约是否由指定节点持有。
    pub fn is_held_by(&self, node: &str) -> bool {
        self.holder_node.as_deref() == Some(node)
    }

    /// 租约是否可被接管：无人持有，或心跳已超过 TTL。
    pub fn is_available(&self, now_ms: i64, ttl_ms: i64) -> bool {
        match self.holder_node.as_deref() {
            None => true,
            Some(_) => self.heartbeat_ms <= now_ms.saturating_sub(ttl_ms.max(1)),
        }
    }

    /// 心跳距现在多少毫秒；无人持有或交接后心跳被清零时为 `None`。
    ///
    /// 主动交接会把 `heartbeat_ms` 写成 0：此刻新主机还没发过心跳，报「距 1970 年多少毫秒」
    /// 只会误导现场，按「暂无心跳」处理，等新主机第一轮心跳写回真实值。
    pub fn heartbeat_age_ms(&self, now_ms: i64) -> Option<i64> {
        match self.holder_node.as_deref() {
            None => None,
            Some(_) if self.heartbeat_ms <= 0 => None,
            Some(_) => Some(now_ms.saturating_sub(self.heartbeat_ms).max(0)),
        }
    }

    /// 对外投影（接口与健康视图共用，字段名与契约一致）。
    pub fn to_json(&self, now_ms: i64) -> serde_json::Value {
        serde_json::json!({
            "holder_node": self.holder_node,
            "epoch": self.epoch,
            "heartbeat_ms": self.heartbeat_ms,
            "promoted_ms": self.promoted_ms,
            "updated_ms": self.updated_ms,
            "heartbeat_age_ms": self.heartbeat_age_ms(now_ms),
            "caliber": HA_LEASE_CALIBER,
        })
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Store {
    /// 读当前租约；行不存在时按「无人持有、epoch 0」返回，不报错（老库首次升级时也能自洽）。
    pub async fn ha_lease(&self) -> StoreResult<HaLease> {
        let row = sqlx::query(
            "SELECT holder_node, epoch, heartbeat_ms, promoted_ms, updated_ms FROM ha_lease WHERE lease_id = 'primary'",
        )
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(row) => Ok(HaLease {
                holder_node: read_optional_text(&row, "holder_node")?,
                epoch: row.try_get("epoch")?,
                heartbeat_ms: row.try_get("heartbeat_ms")?,
                promoted_ms: row.try_get("promoted_ms")?,
                updated_ms: row.try_get("updated_ms")?,
            }),
            None => Ok(HaLease {
                holder_node: None,
                epoch: 0,
                heartbeat_ms: 0,
                promoted_ms: 0,
                updated_ms: 0,
            }),
        }
    }

    /// 尝试接管：只有「无人持有」「自己已持有」或「心跳过期」时才成功，成功即 `epoch` 加一。
    ///
    /// 返回 `None` 表示租约被别人持有且心跳仍然新鲜——本实例应当继续当备机。
    pub async fn ha_try_acquire(&self, node: &str, ttl_ms: i64) -> StoreResult<Option<HaLease>> {
        let now = now_ms();
        let cutoff = now.saturating_sub(ttl_ms.max(1));
        let result = sqlx::query(
            "UPDATE ha_lease SET holder_node = ?, epoch = epoch + 1, heartbeat_ms = ?, \
             promoted_ms = ?, updated_ms = ? \
             WHERE lease_id = 'primary' \
               AND (holder_node IS NULL OR holder_node = ? OR heartbeat_ms <= ?)",
        )
        .bind(node)
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(node)
        .bind(cutoff)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        Ok(Some(self.ha_lease().await?))
    }

    /// 续约：必须仍是自己持有且心跳未过期。返回 `false` 表示已被别人接管，本实例应立即降为备机。
    pub async fn ha_renew(&self, node: &str, ttl_ms: i64) -> StoreResult<bool> {
        let now = now_ms();
        let cutoff = now.saturating_sub(ttl_ms.max(1));
        let result = sqlx::query(
            "UPDATE ha_lease SET heartbeat_ms = ?, updated_ms = ? \
             WHERE lease_id = 'primary' AND holder_node = ? AND heartbeat_ms > ?",
        )
        .bind(now)
        .bind(now)
        .bind(node)
        .bind(cutoff)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// 主动交接：只有当前持有者能发起。`to = None` 表示交还给「无人持有」，让任意备机接管。
    ///
    /// 交给某个节点时把 `heartbeat_ms` 写成当前时间：交接意味着「从这一刻起这个节点该活着」，
    /// 目标节点下一轮心跳靠「持有者=自己」直接续约；其他人若拿到 0 心跳就会立刻抢走，
    /// 旧主甚至能在交接后把自己抢回来，交接就失去意义。
    /// 成功返回交接后的租约；发起方随后自行降为备机。
    pub async fn ha_handover(&self, from: &str, to: Option<&str>) -> StoreResult<HaLease> {
        let now = now_ms();
        let (heartbeat_ms, promoted_ms) = match to {
            Some(_) => (now, now),
            None => (0, 0),
        };
        let result = sqlx::query(
            "UPDATE ha_lease SET holder_node = ?, epoch = epoch + 1, heartbeat_ms = ?, \
             promoted_ms = ?, updated_ms = ? \
             WHERE lease_id = 'primary' AND holder_node = ?",
        )
        .bind(to)
        .bind(heartbeat_ms)
        .bind(promoted_ms)
        .bind(now)
        .bind(from)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::Message(format!(
                "节点 {from} 当前不持有租约，无法发起主动交接"
            )));
        }
        self.ha_lease().await
    }
}

/// 供 API 层做「谁是主」判断时读取的时钟，测试可注入固定时间。
pub fn current_time_ms() -> i64 {
    now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ha-lease.sqlite");
        let store = Store::connect(&path).await.unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn 首次接管无人持有的租约并写回持有者与纪元() {
        let (_dir, store) = store().await;
        let before = store.ha_lease().await.unwrap();
        assert_eq!(before.holder_node, None);
        assert_eq!(before.epoch, 0);
        assert!(before.is_available(now_ms(), 15000));

        let lease = store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();
        assert_eq!(lease.holder_node.as_deref(), Some("node-a"));
        assert_eq!(lease.epoch, 1, "接管后纪元必须加一");
        assert!(lease.promoted_ms > 0);
        assert!(lease.heartbeat_ms > 0);
        assert!(lease.is_held_by("node-a"));
        assert!(!lease.is_available(now_ms(), 15000), "心跳新鲜时不能被别人抢");
    }

    #[tokio::test]
    async fn 备机在心跳新鲜时抢不到租约_过期后才能接管() {
        let (_dir, store) = store().await;
        store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();

        assert!(store.ha_try_acquire("node-b", 15000).await.unwrap().is_none());
        assert!(store.ha_try_acquire("node-b", 120000).await.unwrap().is_none());

        // TTL 设为 0 会让任何心跳都算过期：用来模拟「主机失联超过 TTL」。
        let lease = store.ha_try_acquire("node-b", 0).await.unwrap().unwrap();
        assert_eq!(lease.holder_node.as_deref(), Some("node-b"));
        assert_eq!(lease.epoch, 2);
    }

    #[tokio::test]
    async fn 续约只在仍持有且未过期时成功() {
        let (_dir, store) = store().await;
        store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();

        assert!(store.ha_renew("node-a", 15000).await.unwrap());
        assert!(!store.ha_renew("node-b", 15000).await.unwrap(), "非持有者续约必须失败");
        assert!(!store.ha_renew("node-a", 0).await.unwrap(), "心跳过期后不能靠续约复活");

        let lease = store.ha_lease().await.unwrap();
        assert!(lease.is_held_by("node-a"));
    }

    #[tokio::test]
    async fn 主动交接把租约交给目标节点并让对方立刻可续约() {
        let (_dir, store) = store().await;
        store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();

        let handed = store.ha_handover("node-a", Some("node-b")).await.unwrap();
        assert_eq!(handed.holder_node.as_deref(), Some("node-b"));
        assert_eq!(handed.epoch, 2);
        assert!(handed.heartbeat_ms > 0, "交接要给目标节点写一个新鲜心跳，不能让任何人立刻抢");
        assert!(
            !store.ha_try_acquire("node-a", 15000).await.unwrap().is_some(),
            "旧主不能在交接后立刻把租约抢回来"
        );
        assert!(store.ha_renew("node-b", 15000).await.unwrap(), "目标节点靠「持有者=自己」直接接手");
    }

    #[tokio::test]
    async fn 非持有者发起交接被拒绝() {
        let (_dir, store) = store().await;
        store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();

        let error = store.ha_handover("node-b", None).await.unwrap_err();
        assert!(error.to_string().contains("不持有租约"), "{error}");

        let lease = store.ha_lease().await.unwrap();
        assert!(lease.is_held_by("node-a"));
        assert_eq!(lease.epoch, 1);
    }

    #[tokio::test]
    async fn 交还给无人持有后任意节点都能接管() {
        let (_dir, store) = store().await;
        store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();
        let released = store.ha_handover("node-a", None).await.unwrap();
        assert_eq!(released.holder_node, None);
        assert_eq!(released.epoch, 2);

        let lease = store.ha_try_acquire("node-c", 15000).await.unwrap().unwrap();
        assert_eq!(lease.holder_node.as_deref(), Some("node-c"));
        assert_eq!(lease.epoch, 3);
    }

    #[tokio::test]
    async fn 心跳年龄按毫秒计算_无人持有或心跳为零时为空() {
        let (_dir, store) = store().await;
        let empty = store.ha_lease().await.unwrap();
        assert_eq!(empty.heartbeat_age_ms(now_ms()), None);

        store.ha_try_acquire("node-a", 15000).await.unwrap().unwrap();
        let lease = store.ha_lease().await.unwrap();
        let age = lease.heartbeat_age_ms(now_ms()).unwrap();
        assert!((0..5000).contains(&age), "刚续约的心跳不应超过 5 秒：{age}");

        // 交还给「无人持有」时心跳归零：这种残值不能报成「距 1970 年多少毫秒」。
        let released = store.ha_handover("node-a", None).await.unwrap();
        assert_eq!(released.heartbeat_ms, 0);
        assert_eq!(released.heartbeat_age_ms(now_ms()), None);
    }
}
