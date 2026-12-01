//! 把 docx 兼容视图的建表语句打出来，便于人工核对 / 贴进文档。
//!
//! 用法：`cargo run -p persistence --example dump_docx_ddl -- sqlite|mariadb`

use persistence::docx_views::{ddl, DOCX_TABLES};

fn main() {
    let dialect = std::env::args().nth(1).unwrap_or_else(|| "sqlite".into());
    let mariadb = dialect == "mariadb";
    println!("-- docx 段 117–225 兼容视图：{}", if mariadb { "MariaDB" } else { "SQLite" });
    for table in DOCX_TABLES {
        println!("-- {} {}", table.key, table.title);
        for statement in docx_views_per_table(table, mariadb) {
            println!("{statement};");
        }
    }
    println!("-- 合并执行版");
    for statement in ddl(mariadb) {
        println!("{statement};");
    }
}

fn docx_views_per_table(
    table: &persistence::docx_views::DocxTable,
    mariadb: bool,
) -> Vec<String> {
    persistence::docx_views::view_statements(table, mariadb)
}
