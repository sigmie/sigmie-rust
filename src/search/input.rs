//! Split a search bar input into its query, FILTER and SORT sections.
use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup},
};

pub(super) fn trim_text(input: &str) -> &str {
    input.trim_matches(|c: char| c == '\0' || c.is_whitespace())
}

pub(super) fn fold_text(input: &str) -> std::borrow::Cow<'_, str> {
    icu_casemap::CaseMapper::new().fold_string(trim_text(input))
}

pub(super) fn lowercase_term(input: &str) -> String {
    // Lucene lowercases each character independently.
    let mapper = icu_casemap::CaseMapper::new();
    input.chars().map(|ch| mapper.simple_lowercase(ch)).collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SearchInput<'a> {
    pub query: &'a str,
    pub filters: &'a str,
    pub sort: &'a str,
}

impl<'a> SearchInput<'a> {
    pub fn parse(input: &'a str) -> Self {
        let categories = CodePointMapData::<GeneralCategory>::new();
        let word = |c: char| c == '_' || c.is_alphanumeric() || GeneralCategoryGroup::Mark.contains(categories.get(c));
        let mut sections = [None, None, None];
        let mut active = 0;
        let mut start = 0;
        let mut pos = 0;
        while pos < input.len() {
            let tail = &input[pos..];
            let ch = tail.chars().next().unwrap();
            let previous = input[..pos].chars().next_back();
            if matches!(ch, '\'' | '"') && previous.is_none_or(|c| !word(c)) {
                let mut chars = tail[ch.len_utf8()..].char_indices();
                let mut end = None;
                while let Some((i, c)) = chars.next() {
                    if c == '\\' {
                        chars.next();
                    } else if c == ch {
                        end = Some(pos + ch.len_utf8() + i + c.len_utf8());
                        break;
                    }
                }
                if let Some(end) = end
                    && input[end..].chars().next().is_none_or(|c| !word(c))
                {
                    pos = end;
                    continue;
                }
            }
            if previous.is_none_or(char::is_whitespace) {
                let directive = [("FILTER", 1), ("SORT", 2)].into_iter().find(|(name, section)| {
                    *section != active
                        && sections[*section].is_none()
                        && tail
                            .strip_prefix(name)
                            .and_then(|rest| rest.chars().next())
                            .is_some_and(char::is_whitespace)
                });
                if let Some((name, section)) = directive {
                    sections[active] = Some(&input[start..pos]);
                    active = section;
                    let remainder = tail[name.len()..].trim_start();
                    start = input.len() - remainder.len();
                    pos = start;
                    continue;
                }
            }
            pos += ch.len_utf8();
        }
        sections[active] = Some(&input[start..]);
        Self {
            query: sections[0].unwrap_or_default(),
            filters: sections[1].unwrap_or_default().trim(),
            sort: sections[2].unwrap_or_default().trim(),
        }
    }
}

/// Request parameters shared between a search and an application response formatter.
#[derive(Clone, Debug)]
pub struct FormatterParameters {
    pub queries: Vec<String>,
    pub filters: String,
    pub sort: String,
    pub facets: String,
    pub size: usize,
    pub from: usize,
    pub meta: serde_json::Value,
}

impl Default for FormatterParameters {
    fn default() -> Self {
        Self {
            queries: Vec::new(),
            filters: String::new(),
            sort: String::new(),
            facets: String::new(),
            size: 20,
            from: 0,
            meta: serde_json::json!([]),
        }
    }
}

impl FormatterParameters {
    pub fn search<'a>(&self, properties: &'a super::Properties) -> super::Search<'a> {
        let mut search = super::Search::new(properties);
        for query in &self.queries {
            search.query(query);
        }
        search.filters.clone_from(&self.filters);
        search.sort.clone_from(&self.sort);
        search.facets.clone_from(&self.facets);
        search.size = self.size;
        search.offset(self.from);
        search
    }

    pub fn to_raw(&self) -> serde_json::Value {
        serde_json::json!({
            "queryStrings":self.queries, "filterString":self.filters, "sortString":self.sort,
            "facetString":self.facets, "size":self.size, "from":self.from, "meta":self.meta,
        })
    }
}
