use laravel::db::{AnyTransaction, Driver};

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    let id = match tx.driver() {
        Driver::Postgres => "id BIGSERIAL PRIMARY KEY",
        _ => "id INTEGER PRIMARY KEY",
    };
    tx.query(laravel::db::sqlx::AssertSqlSafe(format!(
        "CREATE TABLE users ({id}, email VARCHAR(255) NOT NULL)"
    )))
    .statement()
    .await?;
    Ok(())
}
