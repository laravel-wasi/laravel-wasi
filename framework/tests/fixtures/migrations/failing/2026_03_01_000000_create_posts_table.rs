use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE posts (id INTEGER PRIMARY KEY)").statement().await?;
    tx.query("INSERT INTO missing (id) VALUES (1)").insert().await?;
    Ok(())
}
