use laravel::db::Vector;
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable(embedding(dimensions = 3)))]
pub struct Recipe {
    pub id: i64,
    #[search(full_text)]
    pub title: String,
    #[search(filterable)]
    pub published: bool,
}

impl Searchable for Recipe {}

pub(crate) async fn embed(texts: Vec<String>) -> laravel::Result<Vec<Vector>> {
    texts
        .iter()
        .map(|text| {
            let coordinates = match text.as_str() {
                "pasta" | "Carbonara" | "Pasta for staff" | "Spaghetti" => [1.0, 0.0, 0.0],
                "Fresh pasta with basil" => [0.8, 0.6, 0.0],
                "dessert" | "Chocolate cake" | "Chocolate tart" => [0.0, 1.0, 0.0],
                "Pasta" => [0.0, 0.0, 1.0],
                _ => return Err(laravel::Error::msg(format!("No fixture embedding for {text:?}"))),
            };
            Ok(Vector::from(coordinates.to_vec()))
        })
        .collect()
}
