//! Reading and patching XMP packets. Only the values that change are touched; everything else in
//! a packet, such as develop settings and other programs' fields, stays as it is byte for byte.

use std::ops::Range;

pub const UNREADABLE_XMP: &str = "Existing XMP metadata is unreadable; left the file unchanged";

/// The prefixes used here for the names of properties, and what they stand for.
const NAMESPACES: [(&str, &str); 5] = [
    ("xmp", "http://ns.adobe.com/xap/1.0/"),
    ("dc", "http://purl.org/dc/elements/1.1/"),
    ("lr", "http://ns.adobe.com/lightroom/1.0/"),
    ("digiKam", "http://www.digikam.org/ns/1.0/"),
    ("MicrosoftPhoto", "http://ns.microsoft.com/photo/1.0"),
];

/// Prefix of the property `name` and its namespace.
fn namespace(name: &str) -> (&str, &'static str) {
    let prefix = name.split(':').next().unwrap_or_default();
    (prefix, NAMESPACES.iter().find(|(p, _)| *p == prefix).map_or("", |(_, uri)| uri))
}

/// The attribute that makes the prefix of `name` known.
pub fn declaration(name: &str) -> String {
    let (prefix, uri) = namespace(name);
    format!("xmlns:{prefix}=\"{uri}\"")
}

/// Byte length of the tag starting at `xml[0] == '<'`, including its closing `>`.
/// Quote-aware, because a literal `>` is legal inside an attribute value.
pub fn tag_len(xml: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, b) in xml.bytes().enumerate() {
        match (quote, b) {
            (Some(q), _) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'>') => return Some(i + 1),
            _ => {}
        }
    }
    None
}

enum Tag<'a> {
    Open { name: &'a str, at: Range<usize>, is_empty: bool },
    Close { name: &'a str, at: Range<usize> },
}

struct Broken;

/// The next tag from `pos` on, which moves behind it. Skips comments and the like.
fn next_tag<'a>(xml: &'a str, pos: &mut usize) -> Result<Option<Tag<'a>>, Broken> {
    while let Some(rel) = xml[*pos..].find('<') {
        let start = *pos + rel;
        let rest = &xml[start..];
        let skip = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>"), ("<!", ">")]
            .into_iter()
            .find(|(open, _)| rest.starts_with(open));
        if let Some((open, close)) = skip {
            let len = rest[open.len()..].find(close).ok_or(Broken)?;
            *pos = start + open.len() + len + close.len();
            continue;
        }
        let end = start + tag_len(rest).ok_or(Broken)?;
        *pos = end;
        let inside = &xml[start + 1..end - 1];
        if let Some(name) = inside.strip_prefix('/') {
            return Ok(Some(Tag::Close { name: name.trim_end(), at: start..end }));
        }
        let name = inside.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or_default();
        if name.is_empty() {
            return Err(Broken);
        }
        return Ok(Some(Tag::Open { name, at: start..end, is_empty: inside.ends_with('/') }));
    }
    Ok(None)
}

struct Attribute<'a> {
    name: &'a str,
    /// As written, with entities.
    value: &'a str,
    /// Includes the white space in front of it.
    at: Range<usize>,
}

/// The attributes of an opening tag.
fn attributes(tag: &str) -> Vec<Attribute<'_>> {
    let mut out = Vec::new();
    let space = |from: usize| tag.len() - tag[from..].trim_start().len();
    let mut pos = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
    loop {
        let (start, name_at) = (pos, space(pos));
        let Some(name_len) = tag[name_at..].find(|c: char| c == '=' || c.is_whitespace()) else { break };
        let equals = space(name_at + name_len);
        if name_len == 0 || !tag[equals..].starts_with('=') {
            break;
        }
        let quote_at = space(equals + 1);
        let Some(quote) = tag[quote_at..].chars().next().filter(|c| matches!(c, '"' | '\'')) else { break };
        let Some(len) = tag[quote_at + 1..].find(quote) else { break };
        pos = quote_at + 1 + len + 1;
        out.push(Attribute {
            name: &tag[name_at..name_at + name_len],
            value: &tag[quote_at + 1..quote_at + 1 + len],
            at: start..pos,
        });
    }
    out
}

/// A property element directly inside a top-level `rdf:Description`.
pub struct Property<'a> {
    name: &'a str,
    pub outer: Range<usize>,
    pub inner: Range<usize>,
}

/// The top-level RDF structure of a packet. The same names further down belong to something else,
/// such as a face region or an edit history entry.
pub struct Rdf<'a> {
    xml: &'a str,
    descriptions: Vec<Range<usize>>,
    properties: Vec<Property<'a>>,
    /// Other prefixes for our namespaces, such as `xap` for `xmp` in old files.
    aliases: Vec<(&'a str, &'static str)>,
}

impl<'a> Rdf<'a> {
    /// `None` if the markup is broken.
    pub fn scan(xml: &'a str) -> Option<Self> {
        let mut rdf = Self { xml, descriptions: Vec::new(), properties: Vec::new(), aliases: Vec::new() };
        let mut stack: Vec<&str> = Vec::new();
        let in_description = |stack: &[&str]| matches!(stack, [.., "rdf:RDF", "rdf:Description"]);
        // The opening tag of the property we are in.
        let mut open: Option<(&str, Range<usize>)> = None;
        let mut pos = 0;
        while let Some(tag) = next_tag(xml, &mut pos).ok()? {
            match tag {
                Tag::Open { name, at, is_empty } => {
                    let text = &xml[at.clone()];
                    if text.contains("xmlns:") {
                        rdf.aliases.extend(attributes(text).iter().filter_map(|a| {
                            let theirs = a.name.strip_prefix("xmlns:")?;
                            let (ours, _) = NAMESPACES.iter().find(|(_, uri)| *uri == a.value)?;
                            (theirs != *ours).then_some((theirs, *ours))
                        }));
                    }
                    if name == "rdf:Description" && stack.last() == Some(&"rdf:RDF") {
                        rdf.descriptions.push(at);
                    } else if in_description(&stack) {
                        if is_empty {
                            rdf.properties.push(Property { name, inner: at.end..at.end, outer: at });
                        } else {
                            open = Some((name, at));
                        }
                    }
                    if !is_empty {
                        stack.push(name);
                    }
                }
                Tag::Close { name, at } => {
                    if stack.pop()? != name {
                        return None;
                    }
                    if in_description(&stack)
                        && let Some((name, head)) = open.take()
                    {
                        let (outer, inner) = (head.start..at.end, head.end..at.start);
                        rdf.properties.push(Property { name, outer, inner });
                    }
                }
            }
        }
        stack.is_empty().then_some(rdf)
    }

    /// Whether the packet has a place to put properties.
    pub fn has_description(&self) -> bool {
        !self.descriptions.is_empty()
    }

    /// Whether `found` is just another way to write `name`.
    fn is_same(&self, found: &str, name: &str) -> bool {
        found == name
            || matches!((found.split_once(':'), name.split_once(':')), (Some((theirs, a)), Some((ours, b)))
                if a == b && self.aliases.contains(&(theirs, ours)))
    }

    /// All elements with this name.
    pub fn elements<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s Property<'a>> {
        self.properties.iter().filter(move |p| self.is_same(p.name, name))
    }

    /// A plain text value, in attribute or element form.
    pub fn value(&self, name: &str) -> Option<String> {
        let attribute = self.descriptions.iter().find_map(|head| {
            attributes(&self.xml[head.clone()])
                .iter()
                .find(|a| self.is_same(a.name, name))
                .map(|a| decode_entities(a.value.trim()))
        });
        attribute.or_else(|| {
            let mut texts = self.elements(name).map(|p| plain_text(self.xml[p.inner.clone()].trim()));
            texts.find(|text| !text.is_empty())
        })
    }

    /// Everything except the properties `ours`, to make sure that it stays.
    fn others(&self, ours: &[&str]) -> Vec<&'a str> {
        let is_other = |found: &str| !ours.iter().any(|name| self.is_same(found, name));
        let mut out: Vec<&str> = Vec::new();
        for head in &self.descriptions {
            for a in attributes(&self.xml[head.clone()]) {
                if is_other(a.name) && !a.name.starts_with("xmlns:") {
                    out.extend([a.name, a.value]);
                }
            }
        }
        out.extend(self.properties.iter().filter(|p| is_other(p.name)).map(|p| &self.xml[p.outer.clone()]));
        out
    }

    /// Applies non-overlapping `edits`, puts `new_elements` into the first `rdf:Description`, and
    /// makes sure nothing but the properties named in `ours` has changed.
    pub fn edited(
        &self,
        mut edits: Vec<(Range<usize>, String)>,
        new_elements: &str,
        ours: &[&str],
    ) -> Result<String, String> {
        if !new_elements.is_empty() {
            let head = self.descriptions.first().ok_or(UNREADABLE_XMP)?;
            if self.xml[head.clone()].ends_with("/>") {
                edits.push((head.end - 2..head.end, format!(">{new_elements}</rdf:Description>")));
            } else {
                edits.push((head.end..head.end, new_elements.to_string()));
            }
        }
        // Later positions first, so that the earlier ones stay valid.
        edits.sort_by_key(|(range, _)| (std::cmp::Reverse(range.end), std::cmp::Reverse(range.start)));
        let mut out = self.xml.to_string();
        for (range, text) in edits {
            out.replace_range(range, &text);
        }
        if Rdf::scan(&out).is_some_and(|after| after.others(ours) == self.others(ours)) {
            Ok(out)
        } else {
            Err(UNREADABLE_XMP.into())
        }
    }

    /// The packet without the properties `ours`, wherever they are.
    pub fn without(&self, ours: &[&str]) -> Result<String, String> {
        let mut edits: Vec<_> = ours
            .iter()
            .flat_map(|name| self.elements(name))
            .map(|p| (self.with_indent(&p.outer), String::new()))
            .collect();
        for head in &self.descriptions {
            for a in attributes(&self.xml[head.clone()]) {
                if ours.iter().any(|name| self.is_same(a.name, name)) {
                    edits.push((head.start + a.at.start..head.start + a.at.end, String::new()));
                }
            }
        }
        self.edited(edits, "", ours)
    }

    /// The packet with these attributes added to the first `rdf:Description`.
    pub fn with_attributes(&self, values: &[(&str, String)]) -> Result<String, String> {
        let head = self.descriptions.first().ok_or(UNREADABLE_XMP)?;
        let tag = &self.xml[head.clone()];
        let known = attributes(tag);
        let mut added = String::new();
        for (name, _) in values {
            // The prefixes must be declared on THIS element. A declaration on a sibling
            // `rdf:Description` is out of scope and would make the whole packet malformed XML,
            // which other tools then discard together with the user's keywords and edits.
            let (prefix, uri) = namespace(name);
            match known.iter().find(|a| a.name.strip_prefix("xmlns:") == Some(prefix)) {
                Some(a) if a.value == uri => {}
                Some(_) => return Err(UNREADABLE_XMP.into()),
                None => added.push_str(&format!(" {}", declaration(name))),
            }
        }
        for (name, value) in values {
            added.push_str(&format!(" {name}=\"{value}\""));
        }
        let end = tag.trim_end_matches(['/', '>']).trim_end().len();
        let at = head.start + end;
        self.edited(vec![(at..at, added)], "", &values.iter().map(|(name, _)| *name).collect::<Vec<_>>())
    }

    /// `range` plus the white space in front of it, so that removing it leaves no blank line.
    pub fn with_indent(&self, range: &Range<usize>) -> Range<usize> {
        self.xml[..range.start].trim_end().len()..range.end
    }

    /// The `rdf:li` entries of a property: position and text.
    pub fn list_items(&self, property: &Property) -> Vec<(Range<usize>, String)> {
        let xml = &self.xml[..property.inner.end];
        let mut items = Vec::new();
        let mut open: Option<Range<usize>> = None;
        let mut pos = property.inner.start;
        while let Ok(Some(tag)) = next_tag(xml, &mut pos) {
            match tag {
                Tag::Open { name: "rdf:li", at, is_empty: false } => open = Some(at),
                Tag::Close { name: "rdf:li", at } => {
                    if let Some(head) = open.take() {
                        items.push((head.start..at.end, plain_text(&xml[head.end..at.start])));
                    }
                }
                _ => {}
            }
        }
        items
    }
}

/// Text content with entities and `<![CDATA[…]]>` resolved.
fn plain_text(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some((before, tail)) = rest.split_once("<![CDATA[") {
        let (raw, after) = tail.split_once("]]>").unwrap_or((tail, ""));
        out.push_str(&decode_entities(before));
        out.push_str(raw);
        rest = after;
    }
    out + &decode_entities(rest)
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

pub fn encode_entities(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATING: &[&str] = &["xmp:Rating"];

    fn packet(head: &str, body: &str) -> String {
        format!("<rdf:RDF xmlns:rdf=\"r\"><rdf:Description rdf:about=\"\"{head}>{body}</rdf:Description></rdf:RDF>")
    }

    /// Reads the rating, replaces it, and returns the first of it and the new packet.
    fn rerate(xml: &str) -> (Option<String>, String) {
        let rdf = Rdf::scan(xml).unwrap();
        let bare = rdf.without(RATING).unwrap();
        let new = Rdf::scan(&bare).unwrap().with_attributes(&[("xmp:Rating", "4".into())]).unwrap();
        assert_eq!(Rdf::scan(&new).unwrap().value("xmp:Rating").as_deref(), Some("4"), "{new}");
        (rdf.value("xmp:Rating"), new)
    }

    #[test]
    fn only_real_properties_are_read_and_replaced() {
        let comment = "<!-- <rdf:Description xmp:Rating=\"1\"> <xmp:Rating> -->";
        let nested = "<x:history><rdf:Description xmp:Rating=\"2\"><xmp:Rating>2</xmp:Rating></rdf:Description></x:history>";
        let title = " dc:title=\"was xmp:Rating='5' > \"";
        for (head, body) in [(" xmp:Rating = '3'", ""), ("", "<xmp:Rating >3</xmp:Rating >"), ("", "<xmp:Rating/><xmp:Rating><![CDATA[3]]></xmp:Rating>")] {
            let xml = format!("{comment}{}", packet(&format!("{title}{head}"), &format!("{comment}{nested}{body}<a:b/>")));
            let (old, new) = rerate(&xml);
            assert_eq!(old.as_deref(), Some("3"), "{xml}");
            for kept in [title, nested, "<a:b/>"] {
                assert!(new.contains(kept), "{new}");
            }
            assert_eq!(new.matches(comment).count(), 2);
            assert_eq!(new.matches("xmp:Rating").count(), 2 * 2 + 1 + 3 + 1, "{new}");
        }
        assert!(Rdf::scan(&packet("", "<a><b></a></b>")).is_none());
    }

    #[test]
    fn other_prefixes_for_the_same_namespace_are_understood() {
        let xap = " xmlns:xap=\"http://ns.adobe.com/xap/1.0/\" xap:CreateDate=\"2003\"";
        for (head, body) in [(" xap:Rating=\"5\"", ""), ("", "<xap:Rating>5</xap:Rating>")] {
            let (old, new) = rerate(&packet(&format!("{xap}{head}"), body));
            assert_eq!(old.as_deref(), Some("5"));
            assert!(new.contains("xap:CreateDate=\"2003\"") && !new.contains("xap:Rating"), "{new}");
        }
        // Ours means something else here.
        let other = packet(" xmlns:xmp=\"urn:other\"", "");
        assert!(Rdf::scan(&other).unwrap().with_attributes(&[("xmp:Rating", "4".into())]).is_err());
    }
}
