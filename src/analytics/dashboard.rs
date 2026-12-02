use std::{borrow::Cow, collections::BTreeMap};

use serde_json::{Value, json};

use super::window::holds_calendar_days;
use super::{
    AnalyticsWindow, Breakdown, Funnel, Geo, GroupedMetrics, GroupedTrend, Heatmap, Histogram, Kpi, Metric,
    MultiBreakdown, NumericSummary, Retention, Scopes, Table, Trend, WindowFormat,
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

    fn fields(&self) -> (&'a str, Vec<&'a str>) {
        let metric = |m: Metric<'a>| m.parts().1;
        match self {
            Self::Kpi(w) | Self::Delta(w, ..) => (w.date_field, vec![metric(w.metric)]),
            Self::Trend(w) | Self::Cumulative(w) => (w.date_field, vec![metric(w.metric)]),
            Self::GroupedTrend(w) => (w.trend.date_field, vec![w.group_by, metric(w.trend.metric)]),
            Self::Summary(w) => (w.date_field, vec![w.field]),
            Self::Histogram(w) => (w.date_field, vec![w.field, w.metric.map_or("", metric)]),
            Self::Funnel(w) => (w.date_field, vec![]),
            Self::Geo(w) => (w.date_field, vec![w.field, metric(w.metric)]),
            Self::Table(w) => (w.date_field, vec![]),
            Self::Heatmap(w) => (w.date_field, vec![w.row_field, w.col_field, metric(w.metric)]),
            Self::Retention(w) => (w.date_field, vec![w.cohort_field, w.id_field]),
            Self::Breakdown(w) => (w.date_field, vec![w.group_by, metric(w.metric)]),
            Self::MultiBreakdown(w) | Self::UnionBreakdown(w) => {
                let mut fields = w.group_by.to_vec();
                fields.push(metric(w.metric));
                (w.date_field, fields)
            }
            Self::GroupedMetrics(w) => {
                let mut fields = vec![w.group_by];
                fields.extend(w.metrics.iter().filter_map(|m| m.metric.map(metric)));
                (w.date_field, fields)
            }
        }
    }

    fn validate_scopes(&self, scopes: &Scopes) -> Result<&'a str, String> {
        let (timeline, fields) = self.fields();
        validate_timeline(scopes, timeline)?;
        for field in fields {
            if scopes.scope(field).is_some_and(|path| scopes.scope(path).is_some()) {
                return Err(format!(
                    "Analytics field [{field}] is in nested documents inside other nested documents. Widgets read one nested level."
                ));
            }
        }
        Ok(timeline)
    }

    fn with_mapped_fields<R>(&self, properties: &Properties, use_widget: impl FnOnce(&Widget<'_>) -> R) -> R {
        let (_, fields) = self.fields();
        let text_fields: BTreeMap<_, _> = fields
            .into_iter()
            .filter_map(|name| {
                let (field, _) = properties.resolve(name)?;
                (field.ty() == "text").then(|| (name, field.exact_name(name)))
            })
            .collect();
        let field = |name: &'a str| text_fields.get(name).and_then(Option::as_deref).unwrap_or(name);
        let metric = |metric: Metric<'a>| {
            let name = metric.parts().1;
            match metric {
                Metric::Sum(_) => Metric::Sum(field(name)),
                Metric::Avg(_) => Metric::Avg(field(name)),
                Metric::Min(_) => Metric::Min(field(name)),
                Metric::Max(_) => Metric::Max(field(name)),
                Metric::Median(_) => Metric::Median(field(name)),
                Metric::Unique(_) => Metric::Unique(field(name)),
                Metric::CountValues(_) if text_fields.contains_key(name) => Metric::CountDocumentsWith(name),
                _ => metric,
            }
        };
        let mapped = match self {
            Self::Kpi(w) => Widget::Kpi(Kpi {
                metric: metric(w.metric),
                ..*w
            }),
            Self::Delta(w, from, to) => Widget::Delta(
                Kpi {
                    metric: metric(w.metric),
                    ..*w
                },
                from,
                to,
            ),
            Self::Trend(w) => Widget::Trend(Trend {
                metric: metric(w.metric),
                ..*w
            }),
            Self::Cumulative(w) => Widget::Cumulative(Trend {
                metric: metric(w.metric),
                ..*w
            }),
            Self::GroupedTrend(w) => Widget::GroupedTrend(GroupedTrend {
                group_by: field(w.group_by),
                trend: Trend {
                    metric: metric(w.trend.metric),
                    ..w.trend
                },
                ..*w
            }),
            Self::Summary(w) => Widget::Summary(NumericSummary {
                field: field(w.field),
                ..*w
            }),
            Self::Histogram(w) => Widget::Histogram(Histogram {
                field: field(w.field),
                metric: w.metric.map(metric),
                ..*w
            }),
            Self::Geo(w) => Widget::Geo(Geo {
                field: field(w.field),
                metric: metric(w.metric),
                ..*w
            }),
            Self::Heatmap(w) => Widget::Heatmap(Heatmap {
                row_field: field(w.row_field),
                col_field: field(w.col_field),
                metric: metric(w.metric),
                ..*w
            }),
            Self::Retention(w) => Widget::Retention(Retention {
                id_field: field(w.id_field),
                ..*w
            }),
            Self::Breakdown(w) => Widget::Breakdown(Breakdown {
                group_by: field(w.group_by),
                group_type: w
                    .group_type
                    .or_else(|| properties.resolve(w.group_by).map(|(field, _)| field)),
                metric: metric(w.metric),
                ..*w
            }),
            Self::MultiBreakdown(w) => Widget::MultiBreakdown(MultiBreakdown {
                metric: metric(w.metric),
                ..*w
            }),
            Self::UnionBreakdown(w) => Widget::UnionBreakdown(MultiBreakdown {
                metric: metric(w.metric),
                ..*w
            }),
            Self::Funnel(_) | Self::Table(_) | Self::GroupedMetrics(_) => return use_widget(self),
        };
        use_widget(&mapped)
    }
}

fn validate_timeline(scopes: &Scopes, field: &str) -> Result<(), String> {
    if scopes.scope(field).is_some() {
        return Err(format!(
            "Analytics timeline [{field}] is inside nested documents. The timeline must be a date field of the document."
        ));
    }
    Ok(())
}

fn bucket_zone<'a>(calendar_day: bool, widget: Option<&'a str>, inherited: Option<&'a str>) -> Option<&'a str> {
    if calendar_day { None } else { widget.or(inherited) }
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
    widgets: Vec<(Widget<'a>, Option<WidgetFilter>)>,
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
        self.register(widget, None)
    }

    pub fn add_filtered(&mut self, widget: Widget<'a>, filter: Value) -> &mut Self {
        self.register(widget, Some(WidgetFilter::Query(filter)))
    }

    fn register(&mut self, widget: Widget<'a>, filter: Option<WidgetFilter>) -> &mut Self {
        let entry = (widget, filter);
        if let Some(slot) = self.widgets.iter_mut().find(|(w, _)| w.name() == entry.0.name()) {
            *slot = entry;
        } else {
            self.widgets.push(entry);
        }
        self
    }

    pub fn filter_string(&mut self, input: &str) -> Result<&mut Self, String> {
        crate::search::parse_filter(&self.properties, input)?.strict()?;
        self.filter_strings.push(input.to_owned());
        Ok(self)
    }

    pub fn add_filtered_string(&mut self, widget: Widget<'a>, input: &str) -> Result<&mut Self, String> {
        crate::search::parse_filter(&self.properties, input)?.strict()?;
        Ok(self.register(widget, Some(WidgetFilter::Expression(input.into()))))
    }

    fn compiled_filters(&self) -> Result<(Vec<Value>, Scopes), String> {
        let mut filters = self.filters.clone();
        let mut scopes = self.scopes.clone();
        scopes.include_mapping(&self.properties);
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
        for (widget, filter) in &self.widgets {
            let date_field = widget.validate_scopes(&global)?;
            let compiled = filter.as_ref().map(|f| f.query(&self.properties)).transpose()?;
            let scopes = self.widget_scopes(
                &global,
                compiled
                    .as_deref()
                    .filter(|_| matches!(filter, Some(WidgetFilter::Expression(_)))),
            );
            let filter = compiled.as_deref();
            let calendar_day = holds_calendar_days(&self.properties, date_field);
            let widget_window = self.widget_windows.get(widget.name());
            let window = widget_window
                .or_else(|| {
                    self.window
                        .as_ref()
                        .and_then(|(name, window)| (*name == date_field).then_some(window))
                })
                .map(|window| window.on_timeline(calendar_day));
            let bounds = window.as_deref().map(AnalyticsWindow::bounds);
            let zone = window.as_deref().and_then(AnalyticsWindow::time_zone);
            let raw = widget.with_mapped_fields(&self.properties, |widget| -> Result<Value, String> {
                Ok(match widget {
                    Widget::Kpi(w) => w.aggregation_scoped(&scopes),
                    Widget::Delta(w, from, to) => w.delta_aggregation_scoped(&scopes, from, to),
                    Widget::Trend(w) | Widget::Cumulative(w) => {
                        let (from, to) = bounds.unwrap_or((w.from, w.to));
                        let trend = Trend {
                            from,
                            to,
                            time_zone: bucket_zone(calendar_day, w.time_zone, zone),
                            ..*w
                        };
                        if matches!(widget, Widget::Cumulative(_)) {
                            trend.cumulative_aggregation_scoped(&scopes)
                        } else {
                            trend.aggregation_scoped(&scopes)
                        }
                    }
                    Widget::GroupedTrend(w) => {
                        let (from, to) = bounds.unwrap_or((w.trend.from, w.trend.to));
                        GroupedTrend {
                            trend: Trend {
                                from,
                                to,
                                time_zone: bucket_zone(calendar_day, w.trend.time_zone, zone),
                                ..w.trend
                            },
                            ..*w
                        }
                        .aggregation(&scopes)?
                    }
                    Widget::Summary(w) => w.aggregation_scoped(&scopes),
                    Widget::Histogram(w) => w.aggregation_scoped(&scopes),
                    Widget::Funnel(w) => w.aggregation(),
                    Widget::Geo(w) => w.aggregation_scoped(&scopes)?,
                    Widget::Table(w) => w.aggregation(&self.properties)?,
                    Widget::Heatmap(w) => w.aggregation(&scopes)?,
                    Widget::Retention(w) => {
                        let (from, to) = bounds.unwrap_or((w.from, w.to));
                        let cohort_calendar_day = holds_calendar_days(&self.properties, w.cohort_field);
                        Retention {
                            from,
                            to,
                            time_zone: bucket_zone(calendar_day, w.time_zone, zone),
                            cohort_time_zone: bucket_zone(cohort_calendar_day, w.cohort_time_zone, zone),
                            ..*w
                        }
                        .aggregation(&scopes)?
                    }
                    Widget::Breakdown(w) => w.aggregation(&scopes),
                    Widget::UnionBreakdown(w) => w.union_aggregation(&scopes, &self.properties)?,
                    Widget::MultiBreakdown(w) => w.aggregation(&scopes, &self.properties)?,
                    Widget::GroupedMetrics(w) => w.aggregation(&scopes, &self.properties),
                })
            })?;
            let millis = self
                .properties
                .resolve(date_field)
                .is_some_and(|(property, _)| property.ty() == "date");
            let prepare_window = |range: &mut Value, previous: bool| -> Result<(), String> {
                if let Some(window) = &window {
                    *range = if previous && widget_window.is_some() {
                        window.previous_duration_query(date_field)?
                    } else if previous {
                        window.previous_query(date_field)
                    } else {
                        window.range_query(date_field)
                    };
                }
                if millis
                    && window
                        .as_deref()
                        .is_none_or(|window| window.format == WindowFormat::Iso)
                {
                    super::millis_window(range, date_field);
                }
                if let Some(filter) = filter {
                    *range = json!({"bool":{"filter":[range.take(),filter]}});
                }
                Ok(())
            };
            if let Value::Object(named) = raw {
                for (name, mut bucket) in named {
                    if matches!(widget, Widget::Delta(..)) {
                        for period in ["current", "previous"] {
                            prepare_window(&mut bucket["aggs"][period]["filter"], period == "previous")?;
                        }
                        if let Some(filter) = filter {
                            bucket["filter"] = filter.clone();
                        }
                    } else {
                        prepare_window(&mut bucket["filter"], false)?;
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
            validate_timeline(&global, field)?;
            let mut range = window
                .on_timeline(holds_calendar_days(&self.properties, field))
                .range_query(field);
            if window.format == WindowFormat::Iso
                && self.properties.resolve(field).is_some_and(|(f, _)| f.ty() == "date")
            {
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

    /// Format supplied aggregations. Engine requests check response completeness before formatting.
    pub fn format_response(&self, response: &Value) -> Result<Value, String> {
        let aggs = &response["aggregations"];
        let mut result = json!({});
        let (_, global) = self.compiled_filters()?;
        for (widget, filter) in &self.widgets {
            let compiled = filter.as_ref().map(|f| f.query(&self.properties)).transpose()?;
            let scopes = self.widget_scopes(
                &global,
                compiled
                    .as_deref()
                    .filter(|_| matches!(filter, Some(WidgetFilter::Expression(_)))),
            );
            result[widget.name()] = widget.with_mapped_fields(&self.properties, |widget| -> Result<Value, String> {
                Ok(match widget {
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
                })
            })?;
        }
        Ok(result)
    }

    /// Serialize widget results with percentile labels in the order requested by the caller.
    pub fn format_response_json(&self, response: &Value) -> Result<String, String> {
        let formatted = self.format_response(response)?;
        Ok(super::json_members(self.widgets.iter().map(|(widget, _)| {
            let name = widget.name();
            let value = &formatted[name];
            let encoded = match widget {
                Widget::Summary(NumericSummary {
                    kind: super::SummaryKind::Percentiles(requested),
                    ..
                }) => super::percentile_json(value, requested),
                _ => value.to_string(),
            };
            (name, encoded)
        })))
    }

    pub async fn execute_json(&self, client: &Client, index: &str) -> Result<String, Error> {
        let response = client
            .search(index, &self.request().map_err(Error::Validation)?)
            .await?;
        self.format_response_json(response.raw()).map_err(Error::Validation)
    }

    /// Format a supplied response, including hits and metadata from an incomplete search.
    pub fn format_response_with_hits(&self, response: &Value) -> Result<Value, String> {
        Ok(json!({
            "widgets": self.format_response(response)?,
            "hits": response.get("hits").filter(|hits| !hits.is_null()).cloned().unwrap_or_else(|| json!([])),
            "took": response["took"],
            "timed_out": response.get("timed_out").filter(|flag| !flag.is_null()).cloned().unwrap_or(Value::Bool(false)),
        }))
    }

    /// Execute the dashboard and return widgets, hits, and search metadata.
    ///
    /// Incomplete searches return `Error::Engine` with the original timeout or shard details in
    /// `EngineError::payload`.
    pub async fn execute_with_hits(&self, client: &Client, index: &str) -> Result<Value, Error> {
        let raw = client
            .search(index, &self.request().map_err(Error::Validation)?)
            .await?;
        self.format_response_with_hits(raw.raw()).map_err(Error::Validation)
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<Value, Error> {
        let raw = client
            .search(index, &self.request().map_err(Error::Validation)?)
            .await?;
        self.format_response(raw.raw()).map_err(Error::Validation)
    }
}
