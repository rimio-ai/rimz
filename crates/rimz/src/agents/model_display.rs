use std::borrow::Cow;

const MIN_SERIES_LEAD_LETTERS: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedModel {
    series: Option<String>,
    family: Vec<String>,
    version: Option<String>,
    verbatim: Option<String>,
    window: Option<String>,
    has_date_suffix: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RenderedModel {
    pub(crate) series: Option<String>,
    core: String,
    pub(crate) children: Vec<String>,
}

impl RenderedModel {
    pub(crate) fn for_kind(id: &str, kind: &str) -> Self {
        ParsedModel::parse(id).render(home_series(kind))
    }

    pub(crate) fn from_observation(
        kind: &str,
        display_name: Option<&str>,
        context_id: Option<&str>,
        launch_model: Option<&str>,
    ) -> Option<Self> {
        model_label_source(display_name, context_id, launch_model)
            .map(|raw| Self::for_kind(raw, kind))
    }

    pub(crate) fn full(&self) -> String {
        let name = self.name(self.children.len());
        match self.series.as_deref() {
            Some(series) if name.is_empty() => series.to_owned(),
            Some(series) => format!("{series} {name}"),
            None => name,
        }
    }

    pub(crate) fn name(&self, children: usize) -> String {
        std::iter::once(self.core.as_str())
            .chain(self.children.iter().take(children).map(String::as_str))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModelMatchKey {
    vendor: Option<String>,
    name: String,
    version: Option<String>,
}

impl ModelMatchKey {
    pub(super) fn matches_scope(&self, scope: &Self) -> bool {
        let name_matches = self.name == scope.name
            || self
                .name
                .strip_prefix(scope.name.as_str())
                .is_some_and(|rest| rest.starts_with(' '));
        name_matches
            && self.vendor_agrees(scope)
            && (scope.version.is_none() || self.version == scope.version)
    }

    fn vendor_agrees(&self, other: &Self) -> bool {
        self.vendor.is_none() || other.vendor.is_none() || self.vendor == other.vendor
    }

    fn names_same(&self, other: &Self) -> bool {
        self.name == other.name && self.vendor_agrees(other)
    }

    pub(super) fn same_model(&self, other: &Self) -> bool {
        self.names_same(other) && self.version == other.version
    }

    pub(super) fn covers(&self, other: &Self) -> bool {
        self.names_same(other)
            && (self.version.is_none() || other.version.is_none() || self.version == other.version)
    }

    pub(super) fn clears_refusal(&self, recorded: &Self) -> bool {
        self.names_same(recorded)
            && (self.version == recorded.version || recorded.version.is_none())
    }
}

impl ParsedModel {
    pub(crate) fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        let (without_window, mut window) = strip_window_qualifier(trimmed);
        let without_effort = strip_effort_suffix(without_window);
        let without_variant = strip_variant_suffix(without_effort);
        let base = if window.is_none() {
            let (stripped, found) = strip_window_qualifier(without_variant);
            window = found;
            stripped
        } else {
            without_variant
        };
        let base = strip_factory_custom_selector(base).unwrap_or(base);
        let base = strip_routing_prefix(base);
        let vendorless = strip_vendor_prefixes(base);
        let base = strip_revision_tail(&vendorless);
        let (base, has_date_suffix) = strip_date_suffix(base);
        let base = base.trim();
        if base.is_empty() {
            return Self {
                series: None,
                family: Vec::new(),
                version: None,
                verbatim: None,
                window,
                has_date_suffix,
            };
        }
        if base.contains(['(', ')', '[', ']']) {
            return Self {
                series: None,
                family: Vec::new(),
                version: None,
                verbatim: Some(base.to_owned()),
                window,
                has_date_suffix,
            };
        }

        let base = spell_point_versions(base);
        let words: Vec<&str> = base
            .split(|ch: char| ch == '-' || ch.is_whitespace())
            .filter(|word| !word.is_empty())
            .collect();
        let Some(&first) = words.first() else {
            return Self {
                series: None,
                family: Vec::new(),
                version: None,
                verbatim: None,
                window,
                has_date_suffix,
            };
        };

        let lead = first
            .bytes()
            .take_while(|byte| byte.is_ascii_alphabetic())
            .count();
        let first_rest = &first[lead..];

        if words.len() == 1 {
            if lead >= MIN_SERIES_LEAD_LETTERS && is_numeric_version(first_rest) {
                return Self {
                    series: Some(title_word(&first[..lead])),
                    family: Vec::new(),
                    version: Some(first_rest.to_owned()),
                    verbatim: None,
                    window,
                    has_date_suffix,
                };
            }
            return Self {
                series: None,
                family: Vec::new(),
                version: None,
                verbatim: Some(title_word(first)),
                window,
                has_date_suffix,
            };
        }

        if lead < MIN_SERIES_LEAD_LETTERS {
            return Self {
                series: None,
                family: words.into_iter().map(title_word).collect(),
                version: None,
                verbatim: None,
                window,
                has_date_suffix,
            };
        }

        let (series, mut version, mut version_open) = if is_numeric_version(first_rest) {
            (
                title_word(&first[..lead]),
                Some(first_rest.to_owned()),
                true,
            )
        } else {
            (title_word(first), None, false)
        };

        let mut family = Vec::new();
        for &word in &words[1..] {
            if version.is_none() {
                if is_numeric_version(word) {
                    version = Some(word.to_owned());
                    version_open = true;
                } else if let Some(prefixed) = prefixed_version(word) {
                    version = Some(prefixed);
                    version_open = true;
                } else {
                    family.push(title_word(word));
                }
            } else if version_open && is_all_digits(word) {
                if let Some(current) = version.as_mut() {
                    current.push('.');
                    current.push_str(word);
                }
            } else {
                version_open = false;
                family.push(title_word(word));
            }
        }

        Self {
            series: Some(series),
            family,
            version: version.map(|version| without_date_components(&version)),
            verbatim: None,
            window,
            has_date_suffix,
        }
    }

    fn render(&self, home_series: Option<&str>) -> RenderedModel {
        let Some(series) = self.series.as_deref() else {
            if let Some(verbatim) = self.verbatim.as_deref() {
                return RenderedModel {
                    series: None,
                    core: verbatim.to_owned(),
                    children: Vec::new(),
                };
            }
            let mut words = shown_words(&self.family).into_iter();
            return RenderedModel {
                series: None,
                core: words.next().unwrap_or_default(),
                children: words.collect(),
            };
        };
        let mut children = shown_words(&self.family);
        let (shown_series, line) = if line_home(series).is_some() {
            (None, Some(series.to_owned()))
        } else {
            let lines = series_lines(series);
            let line = self
                .family
                .iter()
                .find(|word| lines.iter().any(|line| line.eq_ignore_ascii_case(word)))
                .cloned();
            if let Some(at) = line
                .as_deref()
                .and_then(|line| children.iter().position(|word| word == line))
            {
                children.remove(at);
            }
            let hidden =
                line.is_some() && home_series.is_some_and(|home| home.eq_ignore_ascii_case(series));
            ((!hidden).then(|| series.to_owned()), line)
        };
        let version = self.version.as_deref().map(shown_version);
        let core = line
            .iter()
            .chain(version.iter())
            .filter(|word| !word.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        RenderedModel {
            series: shown_series,
            core,
            children,
        }
    }

    pub(crate) fn display_with_window(&self, kind: Option<&str>) -> String {
        let name = self.render(kind.and_then(home_series)).full();
        match self.window.as_deref() {
            Some(window) => format!("{name}[{window}]"),
            None => name,
        }
    }

    pub(super) fn series(&self) -> Option<&str> {
        self.series.as_deref()
    }

    pub(super) fn family(&self) -> &[String] {
        &self.family
    }

    pub(super) fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub(super) fn has_date_suffix(&self) -> bool {
        self.has_date_suffix
    }

    pub(super) fn match_key(&self) -> Option<ModelMatchKey> {
        let family = self.family.join(" ");
        let (vendor, name) = match self.series.as_deref() {
            Some(series) if family.is_empty() => (None, series.to_owned()),
            Some(series) => match line_home(series) {
                Some(home) => (Some(home), format!("{series} {family}")),
                None => (Some(series), family),
            },
            None if family.is_empty() => (None, self.verbatim.clone()?),
            None => (None, family),
        };
        (!name.is_empty()).then(|| ModelMatchKey {
            vendor: vendor.map(str::to_ascii_lowercase),
            name: name.to_ascii_lowercase(),
            version: self.version.as_deref().map(str::to_ascii_lowercase),
        })
    }

    pub(super) fn refusal_key(&self) -> String {
        let mut parts = Vec::new();
        if let Some(series) = self.series.as_deref() {
            parts.push(series.to_ascii_lowercase());
            if let Some(version) = self.version.as_deref() {
                parts.push(version.to_ascii_lowercase());
            }
            for word in &self.family {
                parts.push(word.to_ascii_lowercase());
            }
        } else if !self.family.is_empty() {
            for word in &self.family {
                parts.push(word.to_ascii_lowercase());
            }
        } else if let Some(verbatim) = self.verbatim.as_deref() {
            parts.push(verbatim.to_ascii_lowercase());
        }
        parts.join(" ")
    }
}

fn home_series(kind: &str) -> Option<&'static str> {
    super::registry::spec_by_kind(kind)?
        .launch
        .definitions
        .home_series
}

pub(crate) fn home_series_owner(series: &str) -> Option<&'static str> {
    home_series_spec(series).map(|spec| spec.kind)
}

fn home_series_spec(series: &str) -> Option<&'static super::definition::AgentSpec> {
    super::registry::BUILTINS
        .iter()
        .map(|definition| definition.spec())
        .find(|spec| {
            spec.launch
                .definitions
                .home_series
                .is_some_and(|home| home.eq_ignore_ascii_case(series))
        })
}

pub fn display_model_for_kind(id: &str, kind: Option<&str>) -> String {
    match kind {
        Some(kind) => RenderedModel::for_kind(id, kind).full(),
        None => ParsedModel::parse(id).render(None).full(),
    }
}

pub fn display_model(id: &str) -> String {
    ParsedModel::parse(id).render(None).full()
}

pub(crate) fn model_label_source<'a>(
    display_name: Option<&'a str>,
    context_id: Option<&'a str>,
    launch_model: Option<&'a str>,
) -> Option<&'a str> {
    let display_name = display_name.filter(|value| !value.trim().is_empty());
    let id = context_id
        .filter(|value| !value.trim().is_empty())
        .or_else(|| launch_model.filter(|value| !value.trim().is_empty()));
    match (id, display_name) {
        (Some(id), Some(display))
            if ParsedModel::parse(id).version().is_none()
                && display.bytes().any(|byte| byte.is_ascii_digit()) =>
        {
            Some(display)
        }
        (Some(id), _) => Some(id),
        (None, display) => display,
    }
}

pub(super) fn strip_factory_custom_selector(id: &str) -> Option<&str> {
    let selector = id.trim().strip_prefix("custom:")?;
    let (display_slug, index) = selector.rsplit_once('-')?;
    if display_slug.is_empty() || !is_all_digits(index) {
        return None;
    }
    Some(display_slug)
}

pub(crate) fn window_short(window: u64) -> String {
    if window >= 1_000_000 {
        format!("{}M", window / 1_000_000)
    } else if window >= 1_000 {
        format!("{}k", window / 1_000)
    } else {
        window.to_string()
    }
}

fn strip_window_qualifier(raw: &str) -> (&str, Option<String>) {
    let trimmed = raw.trim_end();
    let qualifier = trimmed
        .strip_suffix(']')
        .and_then(|head| head.rsplit_once('['))
        .or_else(|| {
            trimmed
                .strip_suffix(')')
                .and_then(|head| head.rsplit_once(" ("))
        });
    let Some((name, qualifier)) = qualifier else {
        return (trimmed, None);
    };
    let magnitude = qualifier.strip_suffix(" context").unwrap_or(qualifier);
    let (digits, multiplier) = match magnitude.as_bytes().last() {
        Some(b'k' | b'K') => (&magnitude[..magnitude.len() - 1], 1_000),
        Some(b'm' | b'M') => (&magnitude[..magnitude.len() - 1], 1_000_000),
        _ => return (trimmed, None),
    };
    if !is_all_digits(digits) {
        return (trimmed, None);
    }
    let window = digits
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(multiplier));
    match window {
        Some(window) => (name.trim_end(), Some(window_short(window))),
        None => (trimmed, None),
    }
}

fn strip_effort_suffix(raw: &str) -> &str {
    let trimmed = raw.trim_end();
    let Some((head, tail)) = trimmed.rsplit_once('@') else {
        return trimmed;
    };
    let head = head.trim_end();
    if head.is_empty()
        || tail.is_empty()
        || tail
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '[' | ']' | '(' | ')'))
    {
        return trimmed;
    }
    head
}

fn strip_routing_prefix(raw: &str) -> &str {
    match raw.rsplit_once('/') {
        Some((prefix, rest))
            if !prefix.is_empty()
                && !rest.trim().is_empty()
                && !prefix.chars().any(char::is_whitespace) =>
        {
            rest.trim()
        }
        _ => raw,
    }
}

fn strip_vendor_prefixes(raw: &str) -> Cow<'_, str> {
    let mut rest = raw;
    while let Some((segment, tail)) = rest.split_once('.')
        && segment.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || byte == b'-')
        && !tail.is_empty()
    {
        let leading_letters = tail
            .bytes()
            .take_while(|byte| byte.is_ascii_alphabetic())
            .count();
        if leading_letters < MIN_SERIES_LEAD_LETTERS {
            return Cow::Owned(format!("{segment}-{tail}"));
        }
        if segment.contains('-') && !segment.eq_ignore_ascii_case("us-gov") {
            break;
        }
        rest = tail;
    }
    Cow::Borrowed(rest)
}

fn strip_revision_tail(raw: &str) -> &str {
    let Some((head, tail)) = raw.rsplit_once(|ch: char| ch == '-' || ch.is_whitespace()) else {
        return raw;
    };
    let revision = tail.strip_prefix(['v', 'V']).unwrap_or(tail);
    match revision.split_once(':') {
        Some((major, minor))
            if !head.trim_end().is_empty() && is_all_digits(major) && is_all_digits(minor) =>
        {
            head.trim_end()
        }
        _ => raw,
    }
}

fn spell_point_versions(raw: &str) -> String {
    let bytes = raw.as_bytes();
    raw.char_indices()
        .map(|(index, ch)| {
            let between_digits = matches!(ch, 'p' | 'P')
                && index > 0
                && bytes[index - 1].is_ascii_digit()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
            if between_digits { '.' } else { ch }
        })
        .collect()
}

fn strip_variant_suffix(raw: &str) -> &str {
    match raw.split_once('#') {
        Some((head, tail)) if !head.trim().is_empty() && !tail.chars().any(char::is_whitespace) => {
            head.trim_end()
        }
        _ => raw,
    }
}

fn strip_date_suffix(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim_end();
    let bytes = trimmed.as_bytes();
    if bytes.len() > 11 {
        let split = bytes.len() - 11;
        let sep = bytes[split];
        let tail = &bytes[split + 1..];
        let is_iso_date = (sep == b'-' || sep.is_ascii_whitespace())
            && tail[0..4].iter().all(u8::is_ascii_digit)
            && tail[4] == b'-'
            && tail[5..7].iter().all(u8::is_ascii_digit)
            && tail[7] == b'-'
            && tail[8..10].iter().all(u8::is_ascii_digit);
        if is_iso_date {
            let base = trimmed[..split].trim_end();
            if !base.is_empty() {
                return (base, true);
            }
        }
    }
    if bytes.len() > 8 {
        let split = bytes.len() - 8;
        let sep = bytes[split];
        let tail = &bytes[split + 1..];
        let is_month_year = (sep == b'-' || sep.is_ascii_whitespace())
            && tail[0..2].iter().all(u8::is_ascii_digit)
            && matches!((tail[0] - b'0') * 10 + (tail[1] - b'0'), 1..=12)
            && (tail[2] == b'-' || tail[2].is_ascii_whitespace())
            && tail[3..5] == *b"20"
            && tail[5..7].iter().all(u8::is_ascii_digit);
        if is_month_year {
            let base = trimmed[..split].trim_end();
            if !base.is_empty() {
                return (base, true);
            }
        }
    }
    if bytes.len() > 9 {
        let split = bytes.len() - 9;
        let sep = bytes[split];
        let tail = &bytes[split + 1..];
        if (sep == b'-' || sep.is_ascii_whitespace()) && tail.iter().all(u8::is_ascii_digit) {
            let base = trimmed[..split].trim_end();
            if !base.is_empty() {
                return (base, true);
            }
        }
    }
    (trimmed, false)
}

fn series_lines(series: &str) -> &'static [&'static str] {
    home_series_spec(series).map_or(&[], |spec| spec.launch.definitions.line_names)
}

fn line_home(word: &str) -> Option<&'static str> {
    super::registry::BUILTINS
        .iter()
        .map(|definition| &definition.spec().launch.definitions)
        .find(|definitions| {
            definitions
                .line_names
                .iter()
                .any(|line| line.eq_ignore_ascii_case(word))
        })?
        .home_series
}

fn shown_words(family: &[String]) -> Vec<String> {
    family
        .iter()
        .enumerate()
        .filter(|(index, word)| {
            let next = family.get(index + 1).map(String::as_str);
            !is_noise_word(word, next)
        })
        .map(|(_, word)| word.clone())
        .collect()
}

fn is_noise_word(word: &str, next: Option<&str>) -> bool {
    const NOISE: [&str; 12] = [
        "fast",
        "reasoning",
        "instruct",
        "it",
        "hf",
        "fp8",
        "fp4",
        "bf16",
        "maas",
        "latest",
        "preview",
        "customtools",
    ];
    let lower = word.to_ascii_lowercase();
    let active_parameters = lower
        .strip_prefix('a')
        .and_then(|rest| rest.strip_suffix('b'))
        .is_some_and(is_numeric_version);
    NOISE.contains(&lower.as_str())
        || (lower == "non" && next.is_some_and(|next| next.eq_ignore_ascii_case("reasoning")))
        || active_parameters
        || is_snapshot_code(word)
}

fn shown_version(version: &str) -> String {
    version
        .split('.')
        .filter(|component| !is_snapshot_code(component))
        .collect::<Vec<_>>()
        .join(".")
}

fn without_date_components(version: &str) -> String {
    version
        .split('.')
        .enumerate()
        .filter(|(index, component)| {
            *index == 0 || !(is_all_digits(component) && component.len() == 8)
        })
        .map(|(_, component)| component)
        .collect::<Vec<_>>()
        .join(".")
}

fn is_snapshot_code(word: &str) -> bool {
    is_all_digits(word) && matches!(word.len(), 4 | 6 | 8)
}

fn is_all_digits(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_numeric_version(word: &str) -> bool {
    !word.is_empty() && word.split('.').all(is_all_digits)
}

fn prefixed_version(word: &str) -> Option<String> {
    let first = *word.as_bytes().first()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let rest = &word[1..];
    is_numeric_version(rest).then(|| format!("{}{rest}", (first as char).to_ascii_uppercase()))
}

fn title_word(word: &str) -> String {
    if let Some(series) =
        home_series_spec(word).and_then(|spec| spec.launch.definitions.home_series)
    {
        return series.to_owned();
    }
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests;
