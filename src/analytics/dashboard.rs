use std::{borrow::Cow,collections::BTreeMap};

use serde_json::{Value, json};

use super::{GroupedTrend, Breakdown, MultiBreakdown, Funnel, Geo, GroupedMetrics, Heatmap, Histogram, Kpi, NumericSummary, Retention, Scopes, Table, Trend};
use crate::{engine::{Client, Error}, search::Properties};

pub enum Widget<'a> {
    Kpi(Kpi<'a>),
    Delta(Kpi<'a>, &'a str, &'a str),
    Trend(Trend<'a>),
    GroupedTrend(GroupedTrend<'a>),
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
            Self::GroupedTrend(w) => w.trend.name,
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
    widget_item_filters: BTreeMap<&'a str,Value>,
    search_options: serde_json::Map<String, Value>,
    pub filters: Vec<Value>,
    pub scopes: Scopes,
    pub properties: Properties,
}

impl<'a> Dashboard<'a> {
    /// Configure the engine request shared by dashboard widgets and document hits.
    pub fn search(&mut self, configure: impl FnOnce(&mut serde_json::Map<String, Value>)) -> &mut Self {
        configure(&mut self.search_options);
        self
    }

    pub fn add(&mut self, widget: Widget<'a>) -> &mut Self {
        self.widget_item_filters.remove(widget.name());
        self.widgets.insert(widget.name(), (widget, None));
        self
    }

    pub fn add_filtered(&mut self, widget: Widget<'a>, filter: Value) -> &mut Self {
        self.widget_item_filters.remove(widget.name());
        self.widgets.insert(widget.name(), (widget, Some(filter)));
        self
    }

    pub fn filter_string(&mut self, input: &str) -> Result<&mut Self, String> {
        let query = crate::search::parse_filter(&self.properties, input)?.strict()?;
        self.scopes.apply_item_filters(&query);
        self.filters.push(query);
        Ok(self)
    }

    pub fn add_filtered_string(&mut self, widget: Widget<'a>, input: &str) -> Result<&mut Self, String> {
        let query = crate::search::parse_filter(&self.properties, input)?.strict()?;
        let name = widget.name();
        self.add_filtered(widget, query.clone());
        self.widget_item_filters.insert(name, query);
        Ok(self)
    }

    fn widget_scopes(&self, name: &str) -> Cow<'_, Scopes> {
        if let Some(filter) = self.widget_item_filters.get(name) {
            let mut scopes = self.scopes.clone();
            scopes.apply_item_filters(filter);
            return Cow::Owned(scopes);
        }
        Cow::Borrowed(&self.scopes)
    }

    pub fn request(&self) -> Result<Value, String> {
        let mut aggregations = serde_json::Map::new();
        for (widget, filter) in self.widgets.values() {
            let scopes = self.widget_scopes(widget.name());
            let raw = match widget {
                Widget::Kpi(w) => w.aggregation_scoped(&scopes),
                Widget::Delta(w, from, to) => w.delta_aggregation_scoped(&scopes, from, to),
                Widget::Trend(w) => w.aggregation_scoped(&scopes),
                Widget::GroupedTrend(w) => w.aggregation(&scopes)?,
                Widget::Cumulative(w) => w.cumulative_aggregation_scoped(&scopes),
                Widget::Summary(w) => w.aggregation_scoped(&scopes),
                Widget::Histogram(w) => w.aggregation_scoped(&scopes),
                Widget::Funnel(w) => w.aggregation(),
                Widget::Geo(w) => w.aggregation_scoped(&scopes)?,
                Widget::Table(w) => w.aggregation(&self.properties)?,
                Widget::Heatmap(w) => w.aggregation(&scopes)?,
                Widget::Retention(w) => w.aggregation(&scopes)?,
                Widget::Breakdown(w) => w.aggregation(&scopes),
                Widget::UnionBreakdown(w) => w.union_aggregation(&scopes,&self.properties)?,
                Widget::MultiBreakdown(w) => w.aggregation(&scopes,&self.properties)?,
                Widget::GroupedMetrics(w) => w.aggregation(&scopes, &self.properties),
            };
            if let Value::Object(named) = raw {
                for (name, mut bucket) in named {
                    let prepare_window = |window: &mut Value| {
                        if let Some(field) = window["range"].as_object().and_then(|r| r.keys().next()).cloned()
                            && self.properties.resolve(&field).is_some_and(|(property, _)| property.ty() == "date")
                        {
                            super::millis_window(window, &field);
                        }
                        if let Some(filter) = filter {
                            *window = json!({"bool":{"filter":[window.take(),filter]}});
                        }
                    };
                    if matches!(widget, Widget::Delta(..)) {
                        for period in ["current", "previous"] {
                            prepare_window(&mut bucket["aggs"][period]["filter"]);
                        }
                        if let Some(filter) = filter {
                            bucket["filter"] = filter.clone();
                        }
                    } else {
                        prepare_window(&mut bucket["filter"]);
                    }
                    aggregations.insert(name,bucket);
                }
            }
        }
        let filters = if self.filters.is_empty() { json!([{"match_all":{}}]) } else { json!(self.filters) };
        let mut request = json!({"size":0,"query":{"bool":{"filter":filters}},"aggs":aggregations});
        request.as_object_mut().unwrap().extend(self.search_options.clone());
        Ok(request)
    }

    pub fn format_response(&self, response: &Value) -> Result<Value, String> {
        crate::search::check_response(response)?;
        let aggs = &response["aggregations"];
        let mut result = json!({});
        for (name, (widget, _)) in &self.widgets {
            let scopes = self.widget_scopes(name);
            result[*name] = match widget {
                Widget::Kpi(w) => w.extract_scoped(&scopes, aggs), Widget::Delta(w,..) => w.extract_delta_scoped(&scopes, aggs),
                Widget::GroupedTrend(w) => w.extract(&scopes,aggs),
                Widget::Trend(w) => w.extract_scoped(&scopes, aggs), Widget::Cumulative(w) => w.extract_cumulative_scoped(&scopes, aggs),
                Widget::Summary(w) => w.extract_scoped(&scopes, aggs), Widget::Histogram(w) => w.extract_scoped(&scopes, aggs)?,
                Widget::Funnel(w) => w.extract(aggs), Widget::Geo(w) => w.extract_scoped(&scopes, aggs),
                Widget::Table(w) => w.extract(aggs), Widget::Heatmap(w) => w.extract(&scopes,aggs),
                Widget::Retention(w) => w.extract(&scopes,aggs), Widget::Breakdown(w) => w.extract(&scopes,aggs),
                Widget::UnionBreakdown(w) => w.extract_union(&scopes,&self.properties,aggs)?,
                Widget::MultiBreakdown(w) => w.extract(&scopes,&self.properties,aggs)?,
                Widget::GroupedMetrics(w) => w.extract(&scopes, &self.properties, aggs),
            };
        }
        Ok(result)
    }

    pub fn format_response_with_hits(&self, response: &Value) -> Result<Value, String> {
        Ok(json!({
            "widgets": self.format_response(response)?,
            "hits": response.get("hits").cloned().unwrap_or_else(|| json!({"hits":[]})),
        }))
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<Value, Error> {
        let raw = client.search(index, &self.request().map_err(Error::Validation)?).await?;
        self.format_response(raw.raw()).map_err(Error::Validation)
    }
}
