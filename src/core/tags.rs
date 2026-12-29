//! Keywords (tags) and colour labels, and how photo tools store them in XMP.
//!
//! A tag is a `/`-separated path such as `Places/Europe/Austria`. It is written to every field the
//! common tools look at, because each of them reads a different one:
//!
//! | Field                             | Form                     | Read by                        |
//! |-----------------------------------|--------------------------|--------------------------------|
//! | `dc:subject`                      | last part only           | Windows Explorer, most viewers |
//! | `lr:hierarchicalSubject`          | `Places\|Europe\|Austria`| Lightroom, darktable, Bridge   |
//! | `digiKam:TagsList`                | `Places/Europe/Austria`  | digiKam                        |
//! | `MicrosoftPhoto:LastKeywordXMP`   | `Places/Europe/Austria`  | Windows, digiKam               |

use crate::core::metadata::{strip_xml_attr, xml_tag_len, UNREADABLE_XMP};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

/// Longest tag path that can be typed in.
const MAX_TAG_CHARS: usize = 200;
/// Bookkeeping entries digiKam keeps in its tag tree; never shown, never removed.
const DIGIKAM_INTERNAL: &str = "_digikam_internal_tags_";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ColorLabel {
    #[default]
    None,
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
    /// Any other text another program has stored. Shown and kept, never offered for assigning.
    Other(Arc<str>),
}

impl ColorLabel {
    pub const ASSIGNABLE: [Self; 5] =
        [Self::Red, Self::Yellow, Self::Green, Self::Blue, Self::Purple];

    pub fn name(&self) -> &str {
        match self {
            Self::None => "None",
            Self::Red => "Red",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Other(text) => text,
        }
    }

    pub fn is_none(&self) -> bool {
        *self == Self::None
    }

    /// Fill colour of the label's dot.
    pub fn rgb(&self) -> Option<[f32; 3]> {
        Some(match self {
            Self::None => return None,
            Self::Red => [0.92, 0.30, 0.29],
            Self::Yellow => [0.96, 0.80, 0.25],
            Self::Green => [0.36, 0.76, 0.38],
            Self::Blue => [0.32, 0.58, 0.96],
            Self::Purple => [0.68, 0.44, 0.90],
            Self::Other(_) => [0.62, 0.64, 0.68],
        })
    }

    pub fn from_text(text: &str) -> Self {
        let text = text.trim();
        match text.to_lowercase().as_str() {
            "" | "none" => Self::None,
            "red" => Self::Red,
            "yellow" => Self::Yellow,
            "green" => Self::Green,
            "blue" => Self::Blue,
            "purple" | "magenta" => Self::Purple,
            _ => Self::Other(text.into()),
        }
    }

    /// `digiKam:ColorLabel`: 1 red, 2 orange, 3 yellow, 4 green, 5 blue, 6 magenta, 7 gray,
    /// 8 black, 9 white.
    fn from_digikam(id: u8) -> Self {
        Self::from_text(match id {
            1 => "Red",
            2 => "Orange",
            3 => "Yellow",
            4 => "Green",
            5 => "Blue",
            6 => "Magenta",
            7 => "Gray",
            8 => "Black",
            9 => "White",
            _ => "",
        })
    }

    fn digikam_id(&self) -> u8 {
        match self {
            Self::None => 0,
            Self::Red => 1,
            Self::Yellow => 3,
            Self::Green => 4,
            Self::Blue => 5,
            Self::Purple => 6,
            Self::Other(text) => match text.to_lowercase().as_str() {
                "orange" => 2,
                "gray" => 7,
                "black" => 8,
                "white" => 9,
                _ => 0,
            },
        }
    }
}

/// Tags of one image: sorted, without duplicates, without tags already implied by a deeper one.
/// Cheap to clone; an image without tags needs no allocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagSet(Option<Arc<[String]>>);

impl TagSet {
    pub fn new(tags: impl IntoIterator<Item = String>) -> Self {
        let mut list: Vec<(String, String)> = tags
            .into_iter()
            .filter_map(|t| clean_tag(&t))
            .map(|t| (t.to_lowercase(), t))
            .filter(|(key, _)| !key.starts_with(DIGIKAM_INTERNAL))
            .collect();
        if list.is_empty() {
            return Self::default();
        }
        list.sort_by(|a, b| a.0.cmp(&b.0));
        list.dedup_by(|a, b| a.0 == b.0);
        let implied = Implied::by(list.iter().map(|(key, _)| key.as_str()));
        let tags: Vec<String> = list
            .iter()
            .filter(|(key, _)| !implied.contains(key))
            .map(|(_, tag)| tag.clone())
            .collect();
        Self(Some(tags.into()))
    }

    pub fn as_slice(&self) -> &[String] {
        self.0.as_deref().unwrap_or_default()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, String> {
        self.as_slice().iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub fn contains(&self, tag: &str) -> bool {
        let key = tag.to_lowercase();
        self.iter().any(|t| t.to_lowercase() == key)
    }

    /// Whether an image with these tags belongs below `tag`: `Places` covers `Places/Europe`.
    pub fn is_under(&self, tag: &str) -> bool {
        let key = tag.to_lowercase();
        self.iter().any(|t| {
            let t = t.to_lowercase();
            t.strip_prefix(&key).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    pub fn edited(&self, add: &[String], remove: &[String]) -> Self {
        let gone: HashSet<String> = remove.iter().map(|t| t.to_lowercase()).collect();
        Self::new(
            self.iter()
                .filter(|t| !gone.contains(&t.to_lowercase()))
                .chain(add)
                .cloned(),
        )
    }

    pub fn join(&self, separator: &str) -> String {
        self.as_slice().join(separator)
    }
}

/// Lower-case names that say nothing new next to some deeper tags: their parents, and single
/// words that are one of their parts.
struct Implied(HashSet<String>);

impl Implied {
    fn by<'a>(keys: impl Iterator<Item = &'a str>) -> Self {
        let mut set = HashSet::new();
        for key in keys.filter(|k| k.contains('/')) {
            set.extend(key.match_indices('/').map(|(i, _)| key[..i].to_string()));
            set.extend(key.split('/').map(str::to_string));
        }
        Self(set)
    }

    fn contains(&self, key: &str) -> bool {
        self.0.contains(key)
    }
}

/// `" places / Europe|Austria "` becomes `places/Europe/Austria`.
fn clean_tag(raw: &str) -> Option<String> {
    let parts: Vec<String> = raw
        .split(['/', '|'])
        .map(|part| {
            let text: String = part.chars().filter(|c| !c.is_control()).collect();
            text.trim().to_string()
        })
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Tags typed by the user; `,` and `;` separate several of them (other programs split there too).
pub fn parse_tag_input(text: &str) -> Vec<String> {
    text.split([',', ';'])
        .filter_map(clean_tag)
        .filter(|tag| tag.chars().count() <= MAX_TAG_CHARS)
        .collect()
}

/// Last part of a tag path.
pub fn tag_leaf(tag: &str) -> &str {
    tag.rsplit('/').next().unwrap_or(tag)
}

// ============================================================================
// XMP
// ============================================================================

struct KeywordField {
    name: &'static str,
    xmlns: &'static str,
    container: &'static str,
    /// Separator between the parts of a path; `None` for fields holding the last part only.
    separator: Option<char>,
}

const KEYWORD_FIELDS: [KeywordField; 4] = [
    KeywordField {
        name: "dc:subject",
        xmlns: r#"xmlns:dc="http://purl.org/dc/elements/1.1/""#,
        container: "rdf:Bag",
        separator: None,
    },
    KeywordField {
        name: "lr:hierarchicalSubject",
        xmlns: r#"xmlns:lr="http://ns.adobe.com/lightroom/1.0/""#,
        container: "rdf:Bag",
        separator: Some('|'),
    },
    KeywordField {
        name: "digiKam:TagsList",
        xmlns: r#"xmlns:digiKam="http://www.digikam.org/ns/1.0/""#,
        container: "rdf:Seq",
        separator: Some('/'),
    },
    KeywordField {
        name: "MicrosoftPhoto:LastKeywordXMP",
        xmlns: r#"xmlns:MicrosoftPhoto="http://ns.microsoft.com/photo/1.0""#,
        container: "rdf:Bag",
        separator: Some('/'),
    },
];

const LABEL_FIELDS: [(&str, &str); 2] = [
    ("xmp:Label", r#"xmlns:xmp="http://ns.adobe.com/xap/1.0/""#),
    ("digiKam:ColorLabel", r#"xmlns:digiKam="http://www.digikam.org/ns/1.0/""#),
];

/// A property element directly inside a top-level `rdf:Description`.
struct Property {
    name: Range<usize>,
    outer: Range<usize>,
    inner: Range<usize>,
}

/// Positions of the top-level RDF structure. The same names further down belong to something else,
/// such as a face region or an edit history entry.
struct RdfScan {
    descriptions: Vec<Range<usize>>,
    properties: Vec<Property>,
}

/// `None` if the markup isn't properly nested.
fn scan_rdf(xml: &str) -> Option<RdfScan> {
    let mut scan = RdfScan { descriptions: Vec::new(), properties: Vec::new() };
    let mut stack: Vec<&str> = Vec::new();
    // Name, start and end of the opening tag of the property we are in.
    let mut open: Option<(Range<usize>, Range<usize>)> = None;
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find('<') {
        let at = pos + rel;
        let rest = &xml[at..];
        let skip = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>"), ("<!", ">")]
            .into_iter()
            .find(|(start, _)| rest.starts_with(start));
        if let Some((start, end)) = skip {
            pos = at + start.len() + rest[start.len()..].find(end)? + end.len();
            continue;
        }
        let in_description = |stack: &[&str]| {
            matches!(stack, [.., "rdf:RDF", "rdf:Description"])
        };
        if let Some(tail) = rest.strip_prefix("</") {
            let len = tail.find('>')?;
            if stack.pop()? != tail[..len].trim_end() {
                return None;
            }
            pos = at + 2 + len + 1;
            if in_description(&stack)
                && let Some((name, head)) = open.take()
            {
                scan.properties.push(Property { name, outer: head.start..pos, inner: head.end..at });
            }
            continue;
        }
        let end = at + xml_tag_len(rest)?;
        let head = &xml[at + 1..end - 1];
        let name = head
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .filter(|n| !n.is_empty())?;
        let name_range = at + 1..at + 1 + name.len();
        let self_closing = head.ends_with('/');
        if name == "rdf:Description" && stack.last() == Some(&"rdf:RDF") {
            scan.descriptions.push(at..end);
        } else if in_description(&stack) {
            if self_closing {
                scan.properties.push(Property { name: name_range, outer: at..end, inner: end..end });
            } else {
                open = Some((name_range, at..end));
            }
        }
        if !self_closing {
            stack.push(name);
        }
        pos = end;
    }
    stack.is_empty().then_some(scan)
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').and_then(|end| {
            let ch = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                num => {
                    let num = num.strip_prefix('#')?;
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => num.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((ch, end + 1))
        });
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn encode_entities(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The `rdf:li` entries of a property: position and text.
fn list_items(xml: &str, property: &Property) -> Vec<(Range<usize>, String)> {
    let mut items = Vec::new();
    let mut pos = property.inner.start;
    while let Some(rel) = xml[pos..property.inner.end].find("<rdf:li") {
        let start = pos + rel;
        let Some(head) = xml_tag_len(&xml[start..property.inner.end]) else { break };
        pos = start + head;
        if xml[start..pos].ends_with("/>") {
            continue;
        }
        let Some(len) = xml[pos..property.inner.end].find("</rdf:li>") else { break };
        let end = pos + len + "</rdf:li>".len();
        items.push((start..end, decode_entities(&xml[pos..pos + len])));
        pos = end;
    }
    items
}

fn mentions_keywords(xml: &str) -> bool {
    KEYWORD_FIELDS.iter().any(|f| xml.contains(f.name))
}

/// Tags stored in an XMP packet, plus `extra` single words from elsewhere in the file.
pub fn read_tags(xmp: Option<&str>, extra: Vec<String>) -> TagSet {
    let mut tags = extra;
    if let Some(xml) = xmp.filter(|x| mentions_keywords(x))
        && let Some(scan) = scan_rdf(xml)
    {
        for property in &scan.properties {
            if KEYWORD_FIELDS.iter().any(|f| f.name == &xml[property.name.clone()]) {
                tags.extend(list_items(xml, property).into_iter().map(|(_, text)| text));
            }
        }
    }
    TagSet::new(tags)
}

/// Decides which stored entries survive when an image's tags become `tags`.
pub struct KeepRule {
    keys: HashSet<String>,
    implied: Implied,
}

impl KeepRule {
    pub fn new(tags: &TagSet) -> Self {
        let keys: HashSet<String> = tags.iter().map(|t| t.to_lowercase()).collect();
        let implied = Implied::by(keys.iter().map(String::as_str));
        Self { keys, implied }
    }

    pub fn keeps(&self, stored: &str) -> bool {
        // Not a tag we would have shown: not ours to remove.
        let Some(key) = clean_tag(stored).map(|t| t.to_lowercase()) else { return true };
        key.starts_with(DIGIKAM_INTERNAL) || self.keys.contains(&key) || self.implied.contains(&key)
    }
}

/// Rewrites the keyword fields of `xml` so that they hold `tags`. Entries that stay keep their
/// position and spelling; everything else in the packet is left alone.
pub fn write_tags(xml: &str, tags: &TagSet) -> Result<String, String> {
    if read_tags(Some(xml), Vec::new()) == *tags {
        return Ok(xml.to_string());
    }
    let keep = KeepRule::new(tags);
    let scan = scan_rdf(xml).ok_or(UNREADABLE_XMP)?;
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut new_properties = String::new();
    for field in &KEYWORD_FIELDS {
        let same = |a: &str, b: &str| {
            clean_tag(a).map(|t| t.to_lowercase()) == clean_tag(b).map(|t| t.to_lowercase())
        };
        let properties: Vec<(&Property, Vec<(Range<usize>, String)>)> = scan
            .properties
            .iter()
            .filter(|p| &xml[p.name.clone()] == field.name)
            .map(|p| (p, list_items(xml, p)))
            .collect();
        let mut wanted: Vec<String> = Vec::new();
        for tag in tags.iter() {
            let text = match field.separator {
                None => tag_leaf(tag).to_string(),
                Some(sep) => tag.replace('/', &sep.to_string()),
            };
            let stored = properties
                .iter()
                .flat_map(|(_, items)| items)
                .any(|(_, t)| same(t, &text) || same(t, tag));
            if !stored && !wanted.iter().any(|w| same(w, &text)) {
                wanted.push(text);
            }
        }
        let list = |entries: &[String]| -> String {
            entries.iter().map(|t| format!("<rdf:li>{}</rdf:li>", encode_entities(t))).collect()
        };
        for (n, (property, items)) in properties.iter().enumerate() {
            let additions = if n == 0 { list(&wanted) } else { String::new() };
            if additions.is_empty() && !items.iter().any(|(_, text)| keep.keeps(text)) {
                edits.push((with_indent(xml, &property.outer), String::new()));
                continue;
            }
            for (range, text) in items {
                if !keep.keeps(text) {
                    edits.push((with_indent(xml, range), String::new()));
                }
            }
            if additions.is_empty() {
                continue;
            }
            let inner = &xml[property.inner.clone()];
            if let Some((last, _)) = items.last() {
                edits.push((last.end..last.end, additions));
            } else if let Some(at) = ["</rdf:Bag>", "</rdf:Seq>", "</rdf:Alt>"]
                .iter()
                .find_map(|close| inner.rfind(close))
            {
                let at = property.inner.start + at;
                edits.push((at..at, additions));
            } else {
                // Empty property: replace it as a whole.
                edits.push((property.outer.clone(), String::new()));
                new_properties.push_str(&keyword_property(field, &additions));
            }
        }
        if properties.is_empty() && !wanted.is_empty() {
            new_properties.push_str(&keyword_property(field, &list(&wanted)));
        }
    }
    apply_edits(xml, &scan, edits, &new_properties, &KEYWORD_FIELDS.map(|f| f.name))
}

fn keyword_property(field: &KeywordField, items: &str) -> String {
    let KeywordField { name, xmlns, container, .. } = field;
    format!("<{name} {xmlns}><{container}>{items}</{container}></{name}>")
}

/// `range` plus the white space in front of it, so that removing it leaves no blank line.
fn with_indent(xml: &str, range: &Range<usize>) -> Range<usize> {
    xml[..range.start].trim_end().len()..range.end
}

/// Applies non-overlapping `edits`, puts `new_properties` into the first `rdf:Description`, and
/// makes sure nothing but the properties named in `ours` has changed.
fn apply_edits(
    xml: &str,
    scan: &RdfScan,
    mut edits: Vec<(Range<usize>, String)>,
    new_properties: &str,
    ours: &[&str],
) -> Result<String, String> {
    if !new_properties.is_empty() {
        let head = scan.descriptions.first().ok_or(UNREADABLE_XMP)?;
        if xml[head.clone()].ends_with("/>") {
            edits.push((head.end - 2..head.end, format!(">{new_properties}</rdf:Description>")));
        } else {
            edits.push((head.end..head.end, new_properties.to_string()));
        }
    }
    // Later positions first, so that the earlier ones stay valid.
    edits.sort_by_key(|(range, _)| (std::cmp::Reverse(range.end), std::cmp::Reverse(range.start)));
    let mut out = xml.to_string();
    for (range, text) in edits {
        out.replace_range(range, &text);
    }
    let others = |xml: &str, scan: &RdfScan| -> Vec<String> {
        scan.properties
            .iter()
            .filter(|p| !ours.contains(&&xml[p.name.clone()]))
            .map(|p| xml[p.outer.clone()].to_string())
            .collect()
    };
    let unchanged =
        scan_rdf(&out).is_some_and(|after| others(&out, &after) == others(xml, scan));
    if unchanged { Ok(out) } else { Err(UNREADABLE_XMP.into()) }
}

fn attribute(head: &str, name: &str) -> Option<String> {
    ['"', '\''].into_iter().find_map(|quote| {
        let needle = format!("{name}={quote}");
        head.match_indices(&needle)
            .find(|&(at, _)| at > 0 && head.as_bytes()[at - 1].is_ascii_whitespace())
            .and_then(|(at, _)| {
                let value = &head[at + needle.len()..];
                value.find(quote).map(|end| decode_entities(&value[..end]))
            })
    })
}

/// A plain text value of a top-level property, in attribute or element form.
fn simple_value(xml: &str, scan: &RdfScan, name: &str) -> Option<String> {
    scan.descriptions
        .iter()
        .find_map(|head| attribute(&xml[head.clone()], name))
        .or_else(|| {
            scan.properties
                .iter()
                .find(|p| &xml[p.name.clone()] == name)
                .map(|p| decode_entities(xml[p.inner.clone()].trim()))
        })
}

pub fn read_label(xml: &str) -> ColorLabel {
    if !LABEL_FIELDS.iter().any(|(name, _)| xml.contains(name)) {
        return ColorLabel::None;
    }
    let Some(scan) = scan_rdf(xml) else {
        return ColorLabel::None;
    };
    // digiKam writes both fields, the others only `xmp:Label`, so that one is never out of date.
    let label = simple_value(xml, &scan, LABEL_FIELDS[0].0).map(|v| ColorLabel::from_text(&v));
    match label {
        Some(label) if !label.is_none() => label,
        _ => simple_value(xml, &scan, LABEL_FIELDS[1].0)
            .and_then(|v| v.trim().parse().ok())
            .map(ColorLabel::from_digikam)
            .unwrap_or_default(),
    }
}

pub fn write_label(xml: &str, label: &ColorLabel) -> Result<String, String> {
    if read_label(xml) == *label {
        return Ok(xml.to_string());
    }
    let scan = scan_rdf(xml).ok_or(UNREADABLE_XMP)?;
    let ours = LABEL_FIELDS.map(|(name, _)| name);
    // The description heads change length, so elements and attributes go in separate steps.
    let edits = scan
        .properties
        .iter()
        .filter(|p| ours.contains(&&xml[p.name.clone()]))
        .map(|p| (with_indent(xml, &p.outer), String::new()))
        .collect();
    let mut out = apply_edits(xml, &scan, edits, "", &ours)?;
    let scan = scan_rdf(&out).ok_or(UNREADABLE_XMP)?;
    for head in scan.descriptions.iter().rev() {
        let cleaned = ours
            .iter()
            .fold(out[head.clone()].to_string(), |text, name| strip_xml_attr(&text, name));
        out.replace_range(head.clone(), &cleaned);
    }
    let values = [
        (!label.is_none()).then(|| encode_entities(label.name())),
        Some(label.digikam_id().to_string()),
    ];
    let added: String = LABEL_FIELDS
        .iter()
        .zip(values)
        .filter_map(|((name, xmlns), value)| Some(format!("<{name} {xmlns}>{}</{name}>", value?)))
        .collect();
    let scan = scan_rdf(&out).ok_or(UNREADABLE_XMP)?;
    apply_edits(&out, &scan, Vec::new(), &added, &ours)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(tags: &[&str]) -> TagSet {
        TagSet::new(tags.iter().map(|t| t.to_string()))
    }

    fn packet(head: &str, body: &str) -> String {
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  <rdf:Description rdf:about=\"\"{head}>{body}</rdf:Description>\n </rdf:RDF>\n</x:xmpmeta>"
        )
    }

    fn bag(name: &str, items: &[&str]) -> String {
        let items: String = items.iter().map(|i| format!("\n     <rdf:li>{i}</rdf:li>")).collect();
        format!("\n   <{name}>\n    <rdf:Bag>{items}\n    </rdf:Bag>\n   </{name}>")
    }

    #[test]
    fn implied_and_duplicate_tags_are_hidden() {
        let tags = set(&["Places", "Places/Europe", "places|europe|Austria", "Austria", "Owl", "owl", " ", "_Digikam_Internal_Tags_/X"]);
        assert_eq!(tags.as_slice(), ["Owl", "places/europe/Austria"]);
        assert!(tags.contains("OWL") && !tags.contains("Austria"));
        assert!(tags.is_under("Places") && tags.is_under("places/europe") && !tags.is_under("Pla"));
        assert_eq!(parse_tag_input("a / b, c;; d "), ["a/b", "c", "d"]);
    }

    #[test]
    fn tags_are_written_to_all_fields_and_read_back() {
        let tags = set(&["Places/Europe/Austria", "Owl & <friends>"]);
        for xml in [
            packet("", ""),
            packet("", "").replace("></rdf:Description>", "/>"),
            packet(" dc:title=\"a > b\"", "<dc:rights>x</dc:rights>"),
        ] {
            let out = write_tags(&xml, &tags).unwrap();
            assert_eq!(read_tags(Some(&out), Vec::new()), tags);
            for part in [
                "<rdf:li>Austria</rdf:li>",
                "<rdf:li>Places|Europe|Austria</rdf:li>",
                "<digiKam:TagsList xmlns:digiKam=\"http://www.digikam.org/ns/1.0/\"><rdf:Seq>",
                "<rdf:li>Owl &amp; &lt;friends&gt;</rdf:li>",
            ] {
                assert!(out.contains(part), "{part} missing in {out}");
            }
            assert_eq!(write_tags(&out, &tags).unwrap(), out, "nothing to change");
        }
    }

    #[test]
    fn edits_only_touch_the_tags_concerned() {
        // What Lightroom writes: the leaves and every level of the hierarchy.
        let subject = bag("dc:subject", &["Austria", "Europe", "Places", "Owl", "keep"]);
        let hierarchy =
            bag("lr:hierarchicalSubject", &["Places", "Places|Europe", "Places|Europe|Austria", "Animals|Owl"]);
        let nested = "\n   <mwg-rs:Regions><rdf:Description><dc:subject><rdf:Bag><rdf:li>face</rdf:li></rdf:Bag></dc:subject></rdf:Description></mwg-rs:Regions>";
        let xml = packet("", &format!("{subject}{hierarchy}{nested}"));
        let old = read_tags(Some(&xml), Vec::new());
        assert_eq!(old.as_slice(), ["Animals/Owl", "keep", "Places/Europe/Austria"]);

        let removed = old.edited(&[], &["places/europe/austria".to_string()]);
        let out = write_tags(&xml, &removed).unwrap();
        assert_eq!(read_tags(Some(&out), Vec::new()).as_slice(), ["Animals/Owl", "keep"]);
        assert!(!out.contains("Austria") && !out.contains("Europe"));
        assert!(out.contains(nested), "same name inside another structure stays");
        assert!(out.contains("<rdf:li>Animals|Owl</rdf:li>"));

        // A second tag below the same parent keeps the parents.
        let both = old.edited(&["Places/Europe/Italy".to_string()], &["Places/Europe/Austria".to_string()]);
        let out = write_tags(&xml, &both).unwrap();
        assert_eq!(read_tags(Some(&out), Vec::new()), both);
        assert!(out.contains("<rdf:li>Places|Europe</rdf:li>") && out.contains("<rdf:li>Europe</rdf:li>"));

        let none = write_tags(&xml, &TagSet::default()).unwrap();
        assert!(read_tags(Some(&none), Vec::new()).is_empty());
        assert!(!none.contains("lr:hierarchicalSubject") && none.contains(nested));
    }

    #[test]
    fn internal_entries_and_unusual_layouts_survive() {
        let list = bag("digiKam:TagsList", &["_Digikam_Internal_Tags_/Version", "A"]);
        let xml = packet("", &list);
        let out = write_tags(&xml, &set(&["B"])).unwrap();
        assert!(out.contains("_Digikam_Internal_Tags_/Version") && !out.contains(">A<"));

        for empty in ["<dc:subject/>", "<dc:subject><rdf:Bag/></dc:subject>", "<dc:subject><rdf:Bag></rdf:Bag></dc:subject>"] {
            let out = write_tags(&packet("", empty), &set(&["B"])).unwrap();
            assert_eq!(read_tags(Some(&out), Vec::new()), set(&["B"]), "{empty}");
            assert_eq!(out.matches("<dc:subject").count(), 1);
        }
        // Broken markup is refused, not repaired.
        let broken = packet("", "<dc:subject><rdf:Bag></dc:subject></rdf:Bag>");
        assert!(write_tags(&broken, &set(&["B"])).is_err());
        assert!(write_label(&broken, &ColorLabel::Red).is_err());
    }

    #[test]
    fn labels_are_read_and_written_in_both_forms() {
        for (xml, want) in [
            (packet(" xmp:Label=\"Red\"", ""), ColorLabel::Red),
            (packet("", "<xmp:Label>Purple</xmp:Label>"), ColorLabel::Purple),
            (packet(" digiKam:ColorLabel=\"4\"", ""), ColorLabel::Green),
            (packet(" digiKam:ColorLabel=\"0\" xmp:Label='To Do'", ""), ColorLabel::Other("To Do".into())),
            (packet(" digiKam:ColorLabel=\"2\"", ""), ColorLabel::Other("Orange".into())),
            (packet("", "<x:h><rdf:Description xmp:Label=\"Red\"/></x:h>"), ColorLabel::None),
        ] {
            assert_eq!(read_label(&xml), want, "{xml}");
            for label in ColorLabel::ASSIGNABLE.iter().chain([&ColorLabel::None, &want]) {
                let out = write_label(&xml, label).unwrap();
                assert_eq!(read_label(&out), *label, "{out}");
                assert!(scan_rdf(&out).is_some());
                assert_eq!(write_label(&out, &want).map(|x| read_label(&x)), Ok(want.clone()));
            }
        }
        let nested = packet("", "<x:h><rdf:Description xmp:Label=\"Red\"/></x:h>");
        assert!(write_label(&nested, &ColorLabel::Blue).unwrap().contains("xmp:Label=\"Red\""));
    }
}
