use reqwest::Method;
use serde_json::{Value, json};

use super::index::acknowledged;
use super::response::{Error, SearchResponse, object};
use super::transport::{Body, Client, segment, target};

impl Client {
    pub async fn put_search_script(&self, id: &str, body: &Value) -> Result<(), Error> {
        self.put_resource("_scripts", id, body).await
    }

    pub async fn get_search_script(&self, id: &str) -> Result<Option<Value>, Error> {
        self.get_resource("_scripts", id).await
    }

    pub async fn delete_search_script(&self, id: &str) -> Result<(), Error> {
        self.delete_resource("_scripts", id).await
    }

    pub async fn put_ingest_pipeline(&self, id: &str, body: &Value) -> Result<(), Error> {
        self.put_resource("_ingest/pipeline", id, body).await
    }

    pub async fn get_ingest_pipeline(&self, id: &str) -> Result<Option<Value>, Error> {
        self.get_resource("_ingest/pipeline", id).await
    }

    pub async fn delete_ingest_pipeline(&self, id: &str) -> Result<(), Error> {
        self.delete_resource("_ingest/pipeline", id).await
    }

    pub async fn simulate_ingest_pipeline(&self, id: &str, body: &Value) -> Result<Value, Error> {
        object(body)?;
        let path = format!("/_ingest/pipeline/{}/_simulate", segment(id, false)?);
        Ok(self
            .send(Method::POST, &path, &[], Body::Json(body))
            .await?
            .json)
    }

    pub async fn search_template(
        &self,
        index: &str,
        body: &Value,
    ) -> Result<SearchResponse, Error> {
        object(body)?;
        let response = self
            .send(
                Method::POST,
                &target(index, "_search/template")?,
                &[],
                Body::Json(body),
            )
            .await?;
        SearchResponse::decode(response.status, response.json)
    }

    pub async fn render_template(&self, body: &Value) -> Result<Value, Error> {
        object(body)?;
        Ok(self
            .send(Method::POST, "/_render/template", &[], Body::Json(body))
            .await?
            .json)
    }

    pub async fn analyze(&self, index: &str, body: &Value) -> Result<Value, Error> {
        object(body)?;
        Ok(self
            .send(
                Method::POST,
                &target(index, "_analyze")?,
                &[],
                Body::Json(body),
            )
            .await?
            .json)
    }

    pub async fn explain(&self, index: &str, id: &str, query: &Value) -> Result<Value, Error> {
        object(query)?;
        let path = format!(
            "/{}/_explain/{}",
            segment(index, false)?,
            segment(id, false)?
        );
        let body = json!({ "query": query });
        Ok(self
            .send(Method::POST, &path, &[], Body::Json(&body))
            .await?
            .json)
    }

    async fn put_resource(&self, resource: &str, id: &str, body: &Value) -> Result<(), Error> {
        object(body)?;
        let path = format!("/{resource}/{}", segment(id, false)?);
        let response = self.send(Method::PUT, &path, &[], Body::Json(body)).await?;
        acknowledged(response).map(drop)
    }

    async fn get_resource(&self, resource: &str, id: &str) -> Result<Option<Value>, Error> {
        let path = format!("/{resource}/{}", segment(id, false)?);
        let response = self.exchange(Method::GET, &path, &[], Body::Empty).await?;
        if response.status == 404 {
            return Ok(None);
        }
        response.check()?;
        Ok(Some(response.json))
    }

    async fn delete_resource(&self, resource: &str, id: &str) -> Result<(), Error> {
        let path = format!("/{resource}/{}", segment(id, false)?);
        let response = self.send(Method::DELETE, &path, &[], Body::Empty).await?;
        acknowledged(response).map(drop)
    }
}
