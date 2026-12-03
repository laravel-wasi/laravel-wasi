use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE audits (id INTEGER PRIMARY KEY)").statement().await?;
    Ok(())
}
