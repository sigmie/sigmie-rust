use laravel::db::AnyTransaction;

pub async fn migrate(transaction: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    transaction
        .schema()
        .create("products", |table| {
            table.id();
            table.string("name");
            table.string("sku");
            table.boolean("published");
            table.big_integer("rank");
        })
        .await
}
