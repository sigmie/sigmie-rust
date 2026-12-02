use app::{Product, Recipe};
use laravel::model::{create, update};
use laravel::search::{self, Index};
use laravel::testing::prelude::*;
use sigmie::Sigmie;

fn acceptance_app() -> Application {
    app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SEARCH_ENGINE", "sigmie"),
            ("SEARCH_QUEUE", "false"),
        ])
        .with_env(
            "SEARCH_PREFIX",
            format!(
                "sigmie_laravel_test_{}_",
                laravel::str::ulid().to_string().to_lowercase()
            ),
        )
        .create()
}

#[laravel::test(app = acceptance_app)]
async fn catalog_search_imports_and_tracks_sqlite_models(app: Application) -> laravel::Result<()> {
    let sigmie = app.resolve::<Sigmie>().await;
    assert!(std::ptr::eq(&*sigmie, &*app.resolve::<Sigmie>().await));
    let index = Index::of::<Product>().name;

    app.command("migrate").await.assert_successful();
    app.command("search:index Product")
        .await
        .assert_successful()
        .assert_error_output_contains("products` synced.");
    assert!(sigmie.client().index_exists(&index).await?);

    let result = exercise_catalog(&app).await;

    app.command("search:delete-index Product")
        .await
        .assert_successful()
        .assert_error_output_contains("products` deleted.");
    assert!(!sigmie.client().index_exists(&index).await?);
    result
}

async fn exercise_catalog(app: &Application) -> laravel::Result<()> {
    search::without_syncing(async || {
        for (name, sku, published, rank) in [
            ("Cedar tea", "TEA-C", true, 30),
            ("Alpine tea", "TEA-A", true, 10),
            ("Harbor tea", "TEA-H", true, 20),
            ("Meadow tea", "TEA-M", false, 15),
            ("Garden tea", "TEA-G", true, 5),
            ("Maple syrup", "SYRUP-M", true, 12),
        ] {
            create!(Product {
                name,
                sku,
                published,
                rank
            })
            .await?;
        }
        Ok(())
    })
    .await?;
    assert!(Product::search("tea").keys().await?.is_empty());

    app.command("search:import Product")
        .await
        .assert_successful()
        .assert_error_output_contains("6 `Product` rows imported");
    assert_eq!(Product::search("tea").keys().await?.len(), 5);

    app.get("/api/products?q=tea")
        .await
        .assert_ok()
        .assert_json_path("total", 3)
        .assert_json_path("current_page", 1)
        .assert_json_path("last_page", 2)
        .assert_json_count_at("data", 2)
        .assert_json_path("data.0.name", "Alpine tea")
        .assert_json_path("data.0.sku", "TEA-A")
        .assert_json_path("data.1.name", "Harbor tea");
    app.get("/api/products?q=tea&page=2")
        .await
        .assert_ok()
        .assert_json_path("total", 3)
        .assert_json_path("current_page", 2)
        .assert_json_count_at("data", 1)
        .assert_json_path("data.0.name", "Cedar tea");

    let mut product = create!(Product {
        name: "Jasmine tea",
        sku: "TEA-J",
        published: true,
        rank: 40,
    })
    .await?;
    let jasmine = Product::search("jasmine").first().await?.expect("created product");
    assert_eq!((jasmine.id, jasmine.sku.as_str()), (product.id, "TEA-J"));

    update!(product {
        name: "Ginger tea",
        published: false
    })
    .await?;
    assert!(Product::search("jasmine").keys().await?.is_empty());
    assert_eq!(Product::search("ginger").keys().await?, [product.id]);
    assert!(
        Product::search("ginger")
            .filter(Product::published.eq(true))
            .keys()
            .await?
            .is_empty()
    );

    let id = product.id;
    product.delete().await?;
    assert!(Product::find(id).await?.is_none());
    assert!(Product::search("ginger").keys().await?.is_empty());

    Ok(())
}

#[laravel::test(app = acceptance_app)]
async fn recipes_use_application_embeddings_for_semantic_and_hybrid_search(app: Application) -> laravel::Result<()> {
    app.command("migrate").await.assert_successful();
    app.command("search:index Recipe")
        .await
        .assert_successful()
        .assert_error_output_contains("recipes` synced.");

    let result = exercise_recipes(&app).await;

    app.command("search:delete-index Recipe")
        .await
        .assert_successful()
        .assert_error_output_contains("recipes` deleted.");
    result
}

async fn exercise_recipes(app: &Application) -> laravel::Result<()> {
    let (carbonara, fresh, keyword) = search::without_syncing(async || {
        let carbonara = create!(Recipe {
            title: "Carbonara",
            published: true
        })
        .await?;
        let fresh = create!(Recipe {
            title: "Fresh pasta with basil",
            published: true
        })
        .await?;
        let keyword = create!(Recipe {
            title: "Pasta",
            published: true
        })
        .await?;
        create!(Recipe {
            title: "Pasta for staff",
            published: false
        })
        .await?;
        create!(Recipe {
            title: "Chocolate cake",
            published: true
        })
        .await?;
        Ok((carbonara, fresh, keyword))
    })
    .await?;

    let published_pasta = Recipe::search("pasta").filter(Recipe::published.eq(true));
    assert!(published_pasta.keys().await?.is_empty());
    app.command("search:import Recipe")
        .await
        .assert_successful()
        .assert_error_output_contains("5 `Recipe` rows imported");
    assert_eq!(published_pasta.keys().await?, [keyword.id, fresh.id]);

    let semantic = published_pasta.clone().semantic().min_similarity(0.7);
    let first = semantic.paginate(1).page(1).await?;
    let second = semantic.paginate(1).page(2).await?;
    assert_eq!((first.total(), second.total()), (2, 2));
    assert_eq!((first.items().len(), second.items().len()), (1, 1));
    assert_eq!((first.items()[0].id, second.items()[0].id), (carbonara.id, fresh.id));
    assert_eq!(semantic.min_similarity(0.95).keys().await?, [carbonara.id]);

    let hybrid = published_pasta.hybrid().min_similarity(0.7);
    let first = hybrid.paginate(2).page(1).await?;
    let second = hybrid.paginate(2).page(2).await?;
    assert_eq!((first.total(), second.total()), (3, 3));
    assert_eq!((first.items().len(), second.items().len()), (2, 1));
    let mut ids: Vec<_> = first
        .items()
        .iter()
        .chain(second.items())
        .map(|recipe| recipe.id)
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, [carbonara.id, fresh.id, keyword.id]);
    assert_eq!(
        hybrid.clone().weights(1_000.0, 1.0).keys().await?.first(),
        Some(&keyword.id)
    );
    assert_eq!(hybrid.weights(1.0, 1_000.0).keys().await?.first(), Some(&carbonara.id));

    let mut recipe = create!(Recipe {
        title: "Spaghetti",
        published: true
    })
    .await?;
    let id = recipe.id;
    let related_to = |terms: &str| {
        Recipe::search(terms)
            .semantic()
            .min_similarity(0.95)
            .filter(Recipe::id.eq(id))
    };
    assert_eq!(related_to("pasta").keys().await?, [id]);

    update!(recipe {
        title: "Chocolate tart"
    })
    .await?;
    assert!(related_to("pasta").keys().await?.is_empty());
    assert_eq!(related_to("dessert").keys().await?, [id]);

    let dessert = related_to("dessert");
    recipe.delete().await?;
    assert!(dessert.keys().await?.is_empty());

    Ok(())
}
