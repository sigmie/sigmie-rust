use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Breakdown, MultiBreakdown, Funnel, Geo, GroupedMetrics, Heatmap, Histogram, Kpi, NumericSummary, Retention, Scopes, Table, Trend};
use crate::{engine::{Client, Error}, search::Properties};

pub enum Widget<'a> {
    Kpi(Kpi<'a>),
    Delta(Kpi<'a>, &'a str, &'a str),
    Trend(Trend<'a>),
    Cumulative(Trend<'a>),
    Summary(NumericSummary<'a>),
    Histogram(Histogram<'a>),
    Funnel(Funnel<'a>),
    Geo(Geo<'a>),
    Table(Table<'a>),
    Heatmap(Heatmap<'a>),
    Retention(Retention<'a>),
    Breakdown(Breakdown<'a>),
    MultiBreakdown(MultiBreakdown<'a>),
    UnionBreakdown(MultiBreakdown<'a>),
    GroupedMetrics(GroupedMetrics<'a>),
}

impl<'a> Widget<'a> {
    fn name(&self) -> &'a str {
        match self {
            Self::Kpi(w) | Self::Delta(w,..) => w.name,
            Self::Trend(w) | Self::Cumulative(w) => w.name,
            Self::Summary(w) => w.name, Self::Histogram(w) => w.name, Self::Funnel(w) => w.name,
            Self::Geo(w) => w.name, Self::Table(w) => w.name, Self::Heatmap(w) => w.name,
            Self::Retention(w) => w.name, Self::Breakdown(w) => w.name, Self::MultiBreakdown(w) | Self::UnionBreakdown(w) => w.name,
            Self::GroupedMetrics(w) => w.name,
        }
    }
}

#[derive(Default)]
pub struct Dashboard<'a> {
    widgets: BTreeMap<&'a str, (Widget<'a>, Option<Value>)>,
    pub filters: Vec<Value>,
    pub scopes: Scopes,
    pub properties: Properties,
}

impl<'a> Dashboard<'a> {
    pub fn add(&mut self, widget: Widget<'a>) -> &mut Self {
        self.widgets.insert(widget.name(), (widget, None));
        self
    }

    pub fn add_filtered(&mut self, widget: Widget<'a>, filter: Value) -> &mut Self {
        self.widgets.insert(widget.name(), (widget, Some(filter)));
        self
    }

    pub fn request(&self) -> Result<Value, String> {
        let mut aggregations = serde_json::Map::new();
        for (widget, filter) in self.widgets.values() {
            let raw = match widget {
                Widget::Kpi(w) => w.aggregation(),
                Widget::Delta(w, from, to) => w.delta_aggregation(from, to),
                Widget::Trend(w) => w.aggregation(),
                Widget::Cumulative(w) => w.cumulative_aggregation(),
                Widget::Summary(w) => w.aggregation(),
                Widget::Histogram(w) => w.aggregation(),
                Widget::Funnel(w) => w.aggregation(),
                Widget::Geo(w) => w.aggregation()?,
                Widget::Table(w) => w.aggregation(&self.properties)?,
                Widget::Heatmap(w) => w.aggregation(&self.scopes)?,
                Widget::Retention(w) => w.aggregation(&self.scopes)?,
                Widget::Breakdown(w) => w.aggregation(&self.scopes),
                Widget::UnionBreakdown(w) => w.union_aggregation(&self.scopes,&self.properties)?,
                Widget::MultiBreakdown(w) => w.aggregation(&self.scopes,&self.properties)?,
                Widget::GroupedMetrics(w) => w.aggregation(&self.scopes, &self.properties),
            };
            if let Value::Object(named) = raw {
                for (name, mut bucket) in named {
                    if let Some(filter) = filter {
                        let window = bucket["filter"].take();
                        bucket["filter"] = json!({"bool":{"filter":[window,filter]}});
                    }
                    aggregations.insert(name,bucket);
                }
            }
        }
        Ok(json!({"size":0,"query":{"bool":{"filter":self.filters}},"aggs":aggregations}))
    }

    pub fn format_response(&self, response: &Value) -> Result<Value, String> {
        crate::search::check_response(response)?;
        let aggs = &response["aggregations"];
        let mut result = json!({});
        for (name, (widget, _)) in &self.widgets {
            result[*name] = match widget {
                Widget::Kpi(w) => w.extract(aggs), Widget::Delta(w,..) => w.extract_delta(aggs),
                Widget::Trend(w) => w.extract(aggs), Widget::Cumulative(w) => w.extract_cumulative(aggs),
                Widget::Summary(w) => w.extract(aggs), Widget::Histogram(w) => w.extract(aggs)?,
                Widget::Funnel(w) => w.extract(aggs), Widget::Geo(w) => w.extract(aggs),
                Widget::Table(w) => w.extract(aggs), Widget::Heatmap(w) => w.extract(&self.scopes,aggs),
                Widget::Retention(w) => w.extract(&self.scopes,aggs), Widget::Breakdown(w) => w.extract(&self.scopes,aggs),
                Widget::UnionBreakdown(w) => w.extract_union(&self.scopes,&self.properties,aggs)?,
                Widget::MultiBreakdown(w) => w.extract(&self.scopes,&self.properties,aggs)?,
                Widget::GroupedMetrics(w) => w.extract(&self.scopes, &self.properties, aggs),
            };
        }
        Ok(result)
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<Value, Error> {
        let raw = client.search(index, &self.request().map_err(Error::Validation)?).await?;
        self.format_response(raw.raw()).map_err(Error::Validation)
    }
}
