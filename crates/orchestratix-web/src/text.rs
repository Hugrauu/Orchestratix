//! Texte lisible d'une page HTML, sans bibliothèque : le modèle n'a besoin
//! que des titres, paragraphes et listes, pas de la mise en page.

/// Balises dont tout le contenu est ignoré (code, styles, menus…).
const SKIPPED: [&str; 10] = [
    "script", "style", "noscript", "svg", "template", "iframe", "nav", "footer", "form", "select",
];

/// Balises qui commencent une nouvelle ligne.
const BLOCKS: [&str; 22] = [
    "p",
    "div",
    "br",
    "li",
    "ul",
    "ol",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "table",
    "section",
    "article",
    "main",
    "header",
    "blockquote",
    "pre",
    "dd",
    "dt",
];

/// Titre (balise `<title>`) et texte d'une page HTML.
pub fn html_to_text(html: &str) -> (Option<String>, String) {
    let mut title = None;
    let mut out = String::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        let Some(end) = rest.find('>') else {
            rest = "";
            break;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if closing {
            if BLOCKS.contains(&name.as_str()) {
                out.push('\n');
            }
            continue;
        }
        if name == "title" || SKIPPED.contains(&name.as_str()) {
            let (inner, after) = until_closing(rest, &name);
            if name == "title" && title.is_none() {
                let t = clean_line(&decode_entities(inner));
                if !t.is_empty() {
                    title = Some(t);
                }
            }
            rest = after;
            continue;
        }
        if name == "li" {
            out.push_str("\n- ");
        } else if BLOCKS.contains(&name.as_str()) {
            out.push('\n');
        }
    }
    out.push_str(rest);
    (title, tidy(&decode_entities(&out)))
}

/// Contenu jusqu'à la balise fermante `</name>` (insensible à la casse),
/// et la suite après elle.
fn until_closing<'a>(html: &'a str, name: &str) -> (&'a str, &'a str) {
    let lower = html.to_ascii_lowercase();
    let needle = format!("</{name}");
    match lower.find(&needle) {
        Some(pos) => {
            let after = &html[pos..];
            let next = after.find('>').map_or("", |e| &after[e + 1..]);
            (&html[..pos], next)
        }
        None => (html, ""),
    }
}

/// Remplace les entités HTML courantes par leur caractère.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let end = rest
            .char_indices()
            .take(12)
            .find(|(_, c)| *c == ';')
            .map(|(i, _)| i);
        let decoded = end.and_then(|e| entity(&rest[1..e]).map(|c| (c, e)));
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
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

fn entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "eacute" => 'é',
        "egrave" => 'è',
        "agrave" => 'à',
        "ccedil" => 'ç',
        "rsquo" | "lsquo" => '\'',
        "ldquo" | "rdquo" => '"',
        "laquo" => '«',
        "raquo" => '»',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        _ => return None,
    })
}

fn clean_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Une ligne par bloc, espaces réduits, sans lignes vides en double.
fn tidy(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().map(clean_line) {
        if line.is_empty() || line == "-" {
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_title_and_readable_text_only() {
        let html = r#"<!DOCTYPE html><html><head><title> Breakout &amp; ses suites </title>
            <style>p { color: red }</style><script>alert("x")</script></head>
            <body><nav><a href="/">Accueil</a></nav><!-- pub -->
            <h1>Histoire</h1><p>Créé   par <b>Atari</b> en 1976.</p>
            <ul><li>Balle</li><LI>Raquette</LI></ul>
            <p>4 &lt; 5 &#233;t&#xE9;</p><footer>Mentions</footer></body></html>"#;
        let (title, text) = html_to_text(html);
        assert_eq!(title.as_deref(), Some("Breakout & ses suites"));
        assert_eq!(
            text,
            "Histoire\nCréé par Atari en 1976.\n- Balle\n- Raquette\n4 < 5 été\n"
        );
    }

    #[test]
    fn broken_html_does_not_panic() {
        for html in [
            "<p",
            "a & b",
            "<script>sans fin",
            "&#xFFFFFFFF;",
            "<!-- ouvert",
            "é<é>é",
            "&é;",
            "&ééééééééééééé",
        ] {
            let _ = html_to_text(html);
        }
        assert_eq!(html_to_text("a & b").1, "a & b\n");
    }
}
