//! Split a search bar input into its query, FILTER and SORT sections.
use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup},
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SearchInput<'a> {
    pub query: &'a str,
    pub filters: &'a str,
    pub sort: &'a str,
}

impl<'a> SearchInput<'a> {
    pub fn parse(input: &'a str) -> Self {
        let categories = CodePointMapData::<GeneralCategory>::new();
        let word = |c: char| {
            c == '_'
                || c.is_alphanumeric()
                || GeneralCategoryGroup::Mark.contains(categories.get(c))
        };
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
                let directive = [("FILTER", 1), ("SORT", 2)]
                    .into_iter()
                    .find(|(name, section)| {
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
