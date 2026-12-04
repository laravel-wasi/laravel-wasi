use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("posts", |table| {
            table.id();
            table.big_integer("user_id").index();
            table.string("title");
            table.text("body");
            table.timestamps();
        })
        .await
}
