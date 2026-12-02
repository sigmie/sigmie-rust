use laravel::db::AnyTransaction;

pub async fn migrate(transaction: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    transaction
        .schema()
        .create("recipes", |table| {
            table.id();
            table.string("title");
            table.boolean("published");
        })
        .await
}
