use std::{borrow::Cow, collections::BTreeMap};

use serde_json::{Value, json};

use super::{
    AnalyticsWindow, Breakdown, Funnel, Geo, GroupedMetrics, GroupedTrend, Heatmap, Histogram, Kpi, MultiBreakdown,
    NumericSummary, Retention, Scopes, Table, Trend,
};
use crate::{
    engine::{Client, Error},
    search::Properties,
};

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
            Self::Kpi(w) | Self::Delta(w, ..) => w.name,
            Self::GroupedTrend(w) => w.trend.name,
            Self::Trend(w) | Self::Cumulative(w) => w.name,
            Self::Summary(w) => w.name,
            Self::Histogram(w) => w.name,
            Self::Funnel(w) => w.name,
            Self::Geo(w) => w.name,
            Self::Table(w) => w.name,
            Self::Heatmap(w) => w.name,
            Self::Retention(w) => w.name,
            Self::Breakdown(w) => w.name,
            Self::MultiBreakdown(w) | Self::UnionBreakdown(w) => w.name,
            Self::GroupedMetrics(w) => w.name,
        }
    }
}

enum WidgetFilter {
    Query(Value),
    Expression(String),
}

impl WidgetFilter {
    fn query(&self, properties: &Properties) -> Result<Cow<'_, Value>, String> {
        match self {
            Self::Query(query) => Ok(Cow::Borrowed(query)),
            Self::Expression(input) => crate::search::parse_filter(properties, input)?.strict().map(Cow::Owned),
        }
    }
}

#[derive(Default)]
pub struct Dashboard<'a> {
    widgets: BTreeMap<&'a str, (Widget<'a>, Option<WidgetFilter>)>,
    filter_strings: Vec<String>,
    /// Shared timeline applied to matching widgets and document hits.
    pub window: Option<(&'a str, AnalyticsWindow)>,
    widget_windows: BTreeMap<&'a str, AnalyticsWindow>,
    search_options: serde_json::Map<String, Value>,
    pub filters: Vec<Value>,
    pub scopes: Scopes,
    pub properties: Properties,
}

impl<'a> Dashboard<'a> {
    pub fn window_for(&mut self, widget: &'a str, window: AnalyticsWindow) -> &mut Self {
        self.widget_windows.insert(widget, window);
        self
    }

    /// Configure the engine request shared by dashboard widgets and document hits.
    pub fn search(&mut self, configure: impl FnOnce(&mut serde_json::Map<String, Value>)) -> &mut Self {
        configure(&mut self.search_options);
        self
    }

    pub fn add(&mut self, widget: Widget<'a>) -> &mut Self {
        self.widgets.insert(widget.name(), (widget, None));
        self
    }

    pub fn add_filtered(&mut self, widget: Widget<'a>, filter: Value) -> &mut Self {
        self.widgets
            .insert(widget.name(), (widget, Some(WidgetFilter::Query(filter))));
        self
    }

    pub fn filter_string(&mut self, input: &str) -> Result<&mut Self, String> {
        crate::search::parse_filter(&self.properties, input)?.strict()?;
        self.filter_strings.push(input.to_owned());
        Ok(self)
    }

    pub fn add_filtered_string(&mut self, widget: Widget<'a>, input: &str) -> Result<&mut Self, String> {
        crate::search::parse_filter(&self.properties, input)?.strict()?;
        self.widgets
            .insert(widget.name(), (widget, Some(WidgetFilter::Expression(input.into()))));
        Ok(self)
    }

    fn compiled_filters(&self) -> Result<(Vec<Value>, Scopes), String> {
        let mut filters = self.filters.clone();
        let mut scopes = self.scopes.clone();
        for input in &self.filter_strings {
            let filter = crate::search::parse_filter(&self.properties, input)?.strict()?;
            scopes.apply_item_filters(&filter);
            filters.push(filter);
        }
        Ok((filters, scopes))
    }

    fn widget_scopes<'s>(&self, global: &'s Scopes, filter: Option<&Value>) -> Cow<'s, Scopes> {
        if let Some(filter) = filter {
            let mut scopes = global.clone();
            scopes.apply_item_filters(filter);
            return Cow::Owned(scopes);
        }
        Cow::Borrowed(global)
    }

    pub fn request(&self) -> Result<Value, String> {
        let mut aggregations = serde_json::Map::new();
        let (filters, global) = self.compiled_filters()?;
        for (widget, filter) in self.widgets.values() {
            let compiled = filter.as_ref().map(|f| f.query(&self.properties)).transpose()?;
            let scopes = self.widget_scopes(
                &global,
                compiled
                    .as_deref()
                    .filter(|_| matches!(filter, Some(WidgetFilter::Expression(_)))),
            );
            let filter = compiled.as_deref();
            let window_for = |field: &str| {
                self.widget_windows.get(widget.name()).or_else(|| {
                    self.window
                        .as_ref()
                        .and_then(|(name, window)| (*name == field).then_some(window))
                })
            };
            let bounds = |field: &str| window_for(field).map(AnalyticsWindow::bounds);
            let raw = match widget {
                Widget::Kpi(w) => w.aggregation_scoped(&scopes),
                Widget::Delta(w, from, to) => w.delta_aggregation_scoped(&scopes, from, to),
                Widget::Trend(w) => {
                    let (from, to) = bounds(w.date_field).unwrap_or((w.from, w.to));
                    Trend { from, to, ..*w }.aggregation_scoped(&scopes)
                }
                Widget::GroupedTrend(w) => {
                    let (from, to) = bounds(w.trend.date_field).unwrap_or((w.trend.from, w.trend.to));
                    GroupedTrend {
                        trend: Trend { from, to, ..w.trend },
                        ..*w
                    }
                    .aggregation(&scopes)?
                }
                Widget::Cumulative(w) => {
                    let (from, to) = bounds(w.date_field).unwrap_or((w.from, w.to));
                    Trend { from, to, ..*w }.cumulative_aggregation_scoped(&scopes)
                }
                Widget::Summary(w) => w.aggregation_scoped(&scopes),
                Widget::Histogram(w) => w.aggregation_scoped(&scopes),
                Widget::Funnel(w) => w.aggregation(),
                Widget::Geo(w) => w.aggregation_scoped(&scopes)?,
                Widget::Table(w) => w.aggregation(&self.properties)?,
                Widget::Heatmap(w) => w.aggregation(&scopes)?,
                Widget::Retention(w) => {
                    let (from, to) = bounds(w.date_field).unwrap_or((w.from, w.to));
                    Retention { from, to, ..*w }.aggregation(&scopes)?
                }
                Widget::Breakdown(w) => {
                    let mapped = self.properties.resolve(w.group_by).map(|(field, _)| field);
                    let path = mapped.and_then(|field| field.exact_name(w.group_by));
                    Breakdown {
                        group_by: path.as_deref().unwrap_or(w.group_by),
                        group_type: w.group_type.or(mapped),
                        ..*w
                    }
                    .aggregation(&scopes)
                }
                Widget::UnionBreakdown(w) => w.union_aggregation(&scopes, &self.properties)?,
                Widget::MultiBreakdown(w) => w.aggregation(&scopes, &self.properties)?,
                Widget::GroupedMetrics(w) => w.aggregation(&scopes, &self.properties),
            };
            if let Value::Object(named) = raw {
                for (name, mut bucket) in named {
                    let prepare_window = |range: &mut Value, previous: bool| {
                        if let Some(field) = range["range"].as_object().and_then(|r| r.keys().next()).cloned() {
                            if let Some(window) = window_for(&field) {
                                *range = if previous {
                                    window.previous_query(&field)
                                } else {
                                    window.range_query(&field)
                                };
                            }
                            if self
                                .properties
                                .resolve(&field)
                                .is_some_and(|(property, _)| property.ty() == "date")
                            {
                                super::millis_window(range, &field);
                            }
                        }
                        if let Some(filter) = filter {
                            *range = json!({"bool":{"filter":[range.take(),filter]}});
                        }
                    };
                    if matches!(widget, Widget::Delta(..)) {
                        for period in ["current", "previous"] {
                            prepare_window(&mut bucket["aggs"][period]["filter"], period == "previous");
                        }
                        if let Some(filter) = filter {
                            bucket["filter"] = filter.clone();
                        }
                    } else {
                        prepare_window(&mut bucket["filter"], false);
                    }
                    aggregations.insert(name, bucket);
                }
            }
        }
        let filters = if filters.is_empty() {
            json!([{"match_all":{}}])
        } else {
            json!(filters)
        };
        let mut request = json!({"size":0,"query":{"bool":{"filter":filters}},"aggs":aggregations});
        request.as_object_mut().unwrap().extend(self.search_options.clone());
        if let Some((field, window)) = &self.window {
            let mut range = window.range_query(field);
            if self.properties.resolve(field).is_some_and(|(f, _)| f.ty() == "date") {
                super::millis_window(&mut range, field);
            }
            request["post_filter"] = if let Some(extra) = request.as_object_mut().unwrap().remove("post_filter") {
                json!({"bool":{"filter":[range,extra]}})
            } else {
                range
            };
        }
        Ok(request)
    }

    pub fn format_response(&self, response: &Value) -> Result<Value, String> {
        crate::search::check_response(response)?;
        let aggs = &response["aggregations"];
        let mut result = json!({});
        let (_, global) = self.compiled_filters()?;
        for (name, (widget, filter)) in &self.widgets {
            let compiled = filter.as_ref().map(|f| f.query(&self.properties)).transpose()?;
            let scopes = self.widget_scopes(
                &global,
                compiled
                    .as_deref()
                    .filter(|_| matches!(filter, Some(WidgetFilter::Expression(_)))),
            );
            result[*name] = match widget {
                Widget::Kpi(w) => w.extract_scoped(&scopes, aggs),
                Widget::Delta(w, ..) => w.extract_delta_scoped(&scopes, aggs),
                Widget::GroupedTrend(w) => w.extract(&scopes, aggs),
                Widget::Trend(w) => w.extract_scoped(&scopes, aggs),
                Widget::Cumulative(w) => w.extract_cumulative_scoped(&scopes, aggs),
                Widget::Summary(w) => w.extract_scoped(&scopes, aggs),
                Widget::Histogram(w) => w.extract_scoped(&scopes, aggs)?,
                Widget::Funnel(w) => w.extract(aggs),
                Widget::Geo(w) => w.extract_scoped(&scopes, aggs),
                Widget::Table(w) => w.extract(aggs),
                Widget::Heatmap(w) => w.extract(&scopes, aggs),
                Widget::Retention(w) => w.extract(&scopes, aggs),
                Widget::Breakdown(w) => w.extract(&scopes, aggs),
                Widget::UnionBreakdown(w) => w.extract_union(&scopes, &self.properties, aggs)?,
                Widget::MultiBreakdown(w) => w.extract(&scopes, &self.properties, aggs)?,
                Widget::GroupedMetrics(w) => w.extract(&scopes, &self.properties, aggs),
            };
        }
        Ok(result)
    }

    /// Serialize widget results with percentile labels in the order requested by the caller.
    pub fn format_response_json(&self, response: &Value) -> Result<String, String> {
        let formatted = self.format_response(response)?;
        Ok(super::json_members(self.widgets.iter().map(|(name, (widget, _))| {
            let value = &formatted[*name];
            let encoded = match widget {
                Widget::Summary(NumericSummary {
                    kind: super::SummaryKind::Percentiles(requested),
                    ..
                }) => super::percentile_json(value, requested),
                _ => value.to_string(),
            };
            (*name, encoded)
        })))
    }

    pub async fn execute_json(&self, client: &Client, index: &str) -> Result<String, Error> {
        let response = client
            .search(index, &self.request().map_err(Error::Validation)?)
            .await?;
        self.format_response_json(response.raw()).map_err(Error::Validation)
    }

    pub fn format_response_with_hits(&self, response: &Value) -> Result<Value, String> {
        Ok(json!({
            "widgets": self.format_response(response)?,
            "hits": response.get("hits").cloned().unwrap_or_else(|| json!({"hits":[]})),
        }))
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<Value, Error> {
        let raw = client
            .search(index, &self.request().map_err(Error::Validation)?)
            .await?;
        self.format_response(raw.raw()).map_err(Error::Validation)
    }
}
