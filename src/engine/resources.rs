use reqwest::Method;
use serde_json::{Value, json};

use super::index::acknowledged;
use super::response::{Error, SearchResponse, object};
use super::transport::{Body, Client, segment, target};
use super::IndexDefinition;

#[derive(Clone, Debug, PartialEq)]
pub struct LegacyIndexTemplate {
    pub name: String,
    pub raw: Value,
}

impl LegacyIndexTemplate {
    pub fn from_raw(name: impl Into<String>, raw: Value) -> Result<Self, Error> {
        object(&raw)?;
        Ok(Self { name: name.into(), raw })
    }

    pub fn patterns(&self) -> impl Iterator<Item = &str> {
        self.raw["index_patterns"].as_array().into_iter().flatten().filter_map(Value::as_str)
    }
}

impl Client {
    pub async fn cluster_health(&self, index: &str) -> Result<Value, Error> {
        let path = if index.is_empty() {
            "/_cluster/health".to_owned()
        } else {
            format!("/_cluster/health/{}", segment(index, true)?)
        };
        Ok(self.send(Method::GET, &path, &[], Body::Empty).await?.json)
    }

    pub async fn cluster_state(&self, metric: &str, index: &str, local: bool) -> Result<Value, Error> {
        let mut path = "/_cluster/state".to_owned();
        if !metric.is_empty() || !index.is_empty() {
            path.push('/');
            path.push_str(&segment(if metric.is_empty() { "_all" } else { metric }, true)?);
        }
        if !index.is_empty() {
            path.push('/');
            path.push_str(&segment(index, true)?);
        }
        let params = [("local", "true")];
        Ok(self.send(Method::GET, &path, if local { &params } else { &[] }, Body::Empty).await?.json)
    }

    pub async fn save_legacy_index_template(
        &self,
        name: &str,
        patterns: impl IntoIterator<Item = impl AsRef<str>>,
        definition: &IndexDefinition,
    ) -> Result<LegacyIndexTemplate, Error> {
        let patterns: Vec<String> = patterns.into_iter().map(|pattern| pattern.as_ref().to_owned()).collect();
        if patterns.is_empty() || patterns.iter().any(String::is_empty) {
            return Err(Error::InvalidInput("expected nonempty index template patterns"));
        }
        let body = json!({
            "index_patterns": patterns,
            "settings": definition.create_settings(self.is_serverless()),
            "mappings": definition.mappings(),
        });
        self.put_resource("_template", name, &body).await?;
        LegacyIndexTemplate::from_raw(name, body)
    }

    pub async fn get_legacy_index_template(&self, name: &str) -> Result<Option<LegacyIndexTemplate>, Error> {
        let Some(mut response) = self.get_resource("_template", name).await? else {
            return Ok(None);
        };
        let raw = response.as_object_mut().and_then(|object| object.remove(name))
            .ok_or(Error::InvalidResponse("expected a named index template"))?;
        LegacyIndexTemplate::from_raw(name, raw).map(Some)
    }

    pub async fn delete_legacy_index_template(&self, name: &str) -> Result<(), Error> {
        self.delete_resource("_template", name).await
    }

    pub async fn delete_index_template(&self, name: &str) -> Result<(), Error> {
        self.delete_resource("_index_template", name).await
    }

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
        response.into_search()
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
