//! 兼容视图排障小工具：把建好的视图 SQL 打出来，并实测一行查询。

use persistence::docx_views::table_by_key;
use persistence::Store;

#[tokio::main]
async fn main() {
    sqlx::any::install_default_drivers();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe.sqlite");
    let store = Store::connect(&path).await.unwrap();
    println!("connected: {}", path.display());
    let table = table_by_key("device_communications").unwrap();
    match store.docx_view_rows(table, 5).await {
        Ok(rows) => println!("rows: {}", rows.len()),
        Err(error) => println!("rows error: {error}"),
    }
    let catalog = store.docx_view_catalog().await.unwrap();
    println!(
        "catalog: total={} tables={}",
        catalog["total"],
        catalog["tables"].as_array().map(|a| a.len()).unwrap_or(0)
    );
}
