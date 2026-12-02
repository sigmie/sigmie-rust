mod recipes;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Json, Request};
use laravel::model::model;
use laravel::pagination::Paginator;
use laravel::search::Searchable;
use sigmie_laravel::SigmieServiceProvider;

pub use recipes::Recipe;

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(laravel::db::migrations!("database/migrations"))
        .with_providers(|providers| {
            providers.add(SigmieServiceProvider);
        })
        .with_services(|app| {
            app.search().embed_with(recipes::embed);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/products", search_products);
            });
        })
}

#[model(searchable)]
pub struct Product {
    pub id: i64,
    #[search]
    pub name: String,
    pub sku: String,
    #[search(filterable)]
    pub published: bool,
    #[search(filterable, sortable)]
    pub rank: i64,
}

impl Searchable for Product {}

#[laravel::query]
struct ProductSearch {
    q: String,
}

async fn search_products(request: Request) -> laravel::Result<Json<Paginator<Product>>> {
    let ProductSearch { q } = request.query().await?;
    let products = Product::search(q)
        .filter(Product::published.eq(true))
        .filter(Product::rank.ge(10))
        .order_by(Product::rank.asc())
        .paginate(2)
        .await?;

    Ok(Json(products))
}
