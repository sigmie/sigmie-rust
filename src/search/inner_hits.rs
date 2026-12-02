use super::Properties;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InnerHits {
    paths: Vec<(String, Vec<String>, usize)>,
}
impl InnerHits {
    pub fn requested(&self) -> bool {
        !self.paths.is_empty()
    }

    /// The source fields and result limit for an explicitly requested nested path.
    pub fn settings(&self, path: &str) -> Option<(&[String], usize)> {
        self.paths
            .iter()
            .find(|(requested, _, _)| requested == path)
            .map(|(_, fields, size)| (fields.as_slice(), *size))
    }

    /// Return the total and the visible items for the nearest requested nested path.
    pub fn matches<'a>(hit: &'a Value, mut path: &str) -> (u64, &'a [Value]) {
        let groups = &hit["_matches"];
        loop {
            if let Some(group) = groups.get(path) {
                return (
                    group["total"].as_u64().unwrap_or(0),
                    group["items"].as_array().map(Vec::as_slice).unwrap_or_default(),
                );
            }
            let Some((parent, _)) = path.rsplit_once('.') else {
                return (0, &[]);
            };
            path = parent;
        }
    }

    /// Return the matched paths in the order they were requested.
    pub fn matching_paths<'a>(&'a self, hit: &'a Value) -> impl Iterator<Item = &'a str> {
        self.paths
            .iter()
            .map(|(path, _, _)| path.as_str())
            .filter(|path| hit["_matches"].get(path).is_some())
    }

    pub fn request(&mut self, props: &Properties, fields: &[&str], size: usize) -> Result<(), String> {
        if size == 0 {
            return Err("Inner hits size must be at least 1.".into());
        }
        let mut paths = self.paths.clone();
        for &name in fields {
            let (f, ancestor) = props
                .resolve(name)
                .ok_or_else(|| format!("Field '{name}' does not exist."))?;
            let path = if f.ty() == "nested" {
                name
            } else {
                ancestor.ok_or_else(|| format!("Field '{name}' is not a nested field or inside one."))?
            };
            let position = paths
                .iter()
                .position(|(existing, _, _)| existing == path)
                .unwrap_or_else(|| {
                    paths.push((path.to_owned(), Vec::new(), size));
                    paths.len() - 1
                });
            let (_, fields, limit) = &mut paths[position];
            *limit = size;
            if name == path {
                *fields = vec![path.into()];
            } else if !fields.iter().any(|f| f == path || f == name) {
                fields.push(name.into());
            }
        }
        self.paths = paths;
        Ok(())
    }
    pub(super) fn attach(&self, query: &mut Value, except: &[String], names: &mut BTreeMap<String, (String, bool)>) {
        let Some(obj) = query.as_object_mut() else {
            return;
        };
        if let Some(n) = obj.get_mut("nested") {
            self.attach(&mut n["query"], except, names);
            let Some(path) = n["path"].as_str() else {
                return;
            };
            let requested = self.paths.iter().find(|(requested, _, _)| requested == path);
            let contains_child = self
                .paths
                .iter()
                .any(|(requested, _, _)| requested.strip_prefix(path).is_some_and(|tail| tail.starts_with('.')));
            if requested.is_none() && !contains_child {
                return;
            }
            let size = requested
                .map_or(0, |(_, _, size)| *size)
                .max(if contains_child { 100 } else { 0 });
            let real = requested.is_some();
            let name = format!("{path}#{}{}", names.len() + 1, if real { "" } else { "#parent" });
            names.insert(name.clone(), (path.into(), real));
            n["inner_hits"] = json!({"name":name,"size":size,"_source":requested.map_or(json!(false),|(_,fields,_)|json!({"includes":fields,"excludes":except}))});
        } else if let Some(b) = obj.get_mut("bool") {
            for op in ["must", "should", "must_not", "filter"] {
                if let Some(items) = b.get_mut(op).and_then(Value::as_array_mut) {
                    for q in items {
                        self.attach(q, except, names);
                    }
                }
            }
        } else if let Some(fs) = obj.get_mut("function_score") {
            self.attach(&mut fs["query"], except, names);
        }
    }
    pub fn format(&self, hit: &mut Value, names: &BTreeMap<String, (String, bool)>) {
        if self.paths.is_empty() {
            return;
        }
        let mut found = BTreeMap::new();
        collect(&hit["inner_hits"], &[], names, &mut found);
        let mut results = json!({});
        for (path, _, size) in &self.paths {
            let matches = found.remove(path).unwrap_or_default();
            let mut items: Vec<_> = matches.items.into_iter().collect();
            items.sort_by(|(ai, (a, _)), (bi, (b, _))| b.total_cmp(a).then(ai.cmp(bi)));
            results[path] = json!({"total":matches.count.total(),"items":items.into_iter().take(*size).map(|(_,(_,item))|item).collect::<Vec<_>>()});
        }
        hit["_matches"] = results;
        if let Some(groups) = hit.get_mut("inner_hits").and_then(Value::as_object_mut) {
            groups.retain(|name, _| !names.contains_key(name));
            for group in groups.values_mut() {
                if let Some(hits) = group["hits"]["hits"].as_array_mut() {
                    for hit in hits {
                        if hit["inner_hits"]
                            .as_object()
                            .is_some_and(|o| o.keys().any(|k| names.contains_key(k)))
                        {
                            self.format(hit, names);
                        }
                    }
                }
            }
            if groups.is_empty() {
                hit.as_object_mut().unwrap().remove("inner_hits");
            }
        }
    }
}
#[derive(Default)]
struct Count {
    count: u64,
    children: BTreeMap<u64, Count>,
}
impl Count {
    fn add(&mut self, path: &[u64], n: u64) {
        if let Some((i, tail)) = path.split_first() {
            self.children.entry(*i).or_default().add(tail, n);
        } else {
            self.count = self.count.max(n);
        }
    }
    fn total(&self) -> u64 {
        self.count.max(self.children.values().map(Count::total).sum())
    }
}
#[derive(Default)]
struct Matches {
    count: Count,
    items: BTreeMap<Vec<u64>, (f64, Value)>,
}
fn collect(
    groups: &Value,
    parent: &[u64],
    names: &BTreeMap<String, (String, bool)>,
    found: &mut BTreeMap<String, Matches>,
) {
    for (name, group) in groups.as_object().into_iter().flatten() {
        let Some((path, returned)) = names.get(name) else {
            continue;
        };
        let hits = &group["hits"];
        if *returned {
            let total = &hits["total"];
            found.entry(path.clone()).or_default().count.add(
                parent,
                total.as_u64().or_else(|| total["value"].as_u64()).unwrap_or_default(),
            );
        }
        for item in hits["hits"].as_array().into_iter().flatten() {
            let mut nesting = &item["_nested"];
            let mut offsets = vec![];
            let mut fields = vec![];
            while let (Some(field), Some(i)) = (nesting["field"].as_str(), nesting["offset"].as_u64()) {
                fields.push(field);
                offsets.push(i);
                nesting = &nesting["_nested"];
            }
            if offsets.is_empty() {
                continue;
            }
            if *returned {
                let m = found.entry(path.clone()).or_default();
                let score = item["_score"].as_f64().unwrap_or_default();
                if m.items.get(&offsets).is_none_or(|(s, _)| score > *s) {
                    let mut source = Value::Object(item["_source"].as_object().cloned().unwrap_or_default());
                    source["_offset"] = json!(offsets.last());
                    if offsets.len() > 1 {
                        let relative = fields.join(".") == *path;
                        let mut parents = json!({});
                        for (i, &offset) in offsets[..offsets.len() - 1].iter().enumerate() {
                            parents[if relative {
                                fields[..=i].join(".")
                            } else {
                                fields[i].into()
                            }] = json!(offset);
                        }
                        source["_parents"] = parents;
                    }
                    m.count.add(&offsets, 1);
                    m.items.insert(offsets.clone(), (score, source));
                }
            }
            collect(&item["inner_hits"], &offsets, names, found);
        }
    }
}
