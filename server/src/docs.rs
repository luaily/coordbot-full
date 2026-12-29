//! The documentation on the website, from the same Markdown files people read on GitHub:
//! `docs/` for coordbot full, and a copy of minimal's in `web/minimal-docs/`.

use std::fmt::Write;
use std::sync::LazyLock;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::Router;
use pulldown_cmark::{html, BlockQuoteKind, CowStr, Event, Options, Parser, Tag, TagEnd};

use crate::api::AppState;
use crate::web::{esc, frame, Page, PageError, Signed, Tab, Version};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/docs", get(full_index))
        .route("/docs/{page}", get(full_page))
        .route("/minimal/docs", get(minimal_index))
        .route("/minimal/docs/{page}", get(minimal_page))
}

struct Doc {
    /// The file's name without ".md". The first page, README, has none.
    slug: &'static str,
    title: String,
    /// The headings below the title: id and text.
    sections: Vec<(String, String)>,
    html: String,
}

/// A heading in the list of pages, and the pages below it.
type Group = (&'static str, Vec<Doc>);

macro_rules! docs {
    ($of:expr, $folder:literal, $($group:literal: [$($file:literal),+]),+) => {
        vec![$(($group, vec![$(render(
            $of,
            $file,
            include_str!(concat!($folder, $file, ".md")),
        )),+])),+]
    };
}

static FULL: LazyLock<Vec<Group>> = LazyLock::new(|| {
    docs!(Version::Full, "../../docs/",
        "Get started": ["README", "quickstart", "migrate"],
        "Learn": ["concepts", "daily-use", "discord", "security"],
        "Host a server": ["self-hosting", "operate-server"],
        "Look up": ["cli", "mcp-tools", "configuration", "troubleshooting"])
});

static MINIMAL: LazyLock<Vec<Group>> = LazyLock::new(|| {
    docs!(Version::Minimal, "../web/minimal-docs/",
        "Get started": ["README", "quickstart"],
        "Learn": ["concepts", "daily-use", "security"],
        "Look up": ["cli", "mcp-tools", "configuration", "troubleshooting"])
});

fn groups(of: Version) -> &'static [Group] {
    match of {
        Version::Full => &FULL,
        Version::Minimal => &MINIMAL,
    }
}

fn find(of: Version, slug: &str) -> Option<&'static Doc> {
    let mut all = groups(of).iter().flat_map(|(_, docs)| docs);
    all.find(|d| d.slug == slug)
}

fn address(of: Version, slug: &str) -> String {
    let base = match of {
        Version::Full => "/docs",
        Version::Minimal => "/minimal/docs",
    };
    if slug.is_empty() {
        base.into()
    } else {
        format!("{base}/{slug}")
    }
}

/// The id GitHub gives a heading, so a link works in both places.
fn anchor(heading: &str) -> String {
    heading
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// Links between the files lead to the pages here. All others stay.
fn link(of: Version, to: &str) -> String {
    match to {
        "https://github.com/luaily/ClaudeCoordbot" => return address(Version::Minimal, ""),
        "https://github.com/luaily/coordbot-full/blob/main/docs/README.md" => {
            return address(Version::Full, "")
        }
        _ => {}
    }
    let (file, section) = to.split_once('#').map_or((to, ""), |(f, s)| (f, s));
    match file.strip_suffix(".md") {
        Some(name) if !name.contains('/') => {
            let page = address(of, if name == "README" { "" } else { name });
            if section.is_empty() {
                page
            } else {
                format!("{page}#{section}")
            }
        }
        _ => to.into(),
    }
}

fn note(kind: BlockQuoteKind) -> (&'static str, &'static str) {
    match kind {
        BlockQuoteKind::Note => ("", "Note"),
        BlockQuoteKind::Tip => ("", "Tip"),
        BlockQuoteKind::Important => ("", "Important"),
        BlockQuoteKind::Warning => (" careful", "Warning"),
        BlockQuoteKind::Caution => (" careful", "Caution"),
    }
}

fn render(of: Version, file: &'static str, markdown: &str) -> Doc {
    let options = Options::ENABLE_TABLES | Options::ENABLE_GFM;
    let mut events: Vec<Event> = Parser::new_ext(markdown, options).collect();
    let mut title = String::new();
    let mut sections = Vec::new();
    for i in 0..events.len() {
        if let Event::Start(Tag::Heading { level, .. }) = events[i] {
            let mut text = String::new();
            for e in &events[i..] {
                match e {
                    Event::Text(t) | Event::Code(t) => text.push_str(t),
                    Event::End(TagEnd::Heading(_)) => break,
                    _ => {}
                }
            }
            let name = anchor(&text);
            if let Event::Start(Tag::Heading { id, .. }) = &mut events[i] {
                *id = Some(CowStr::from(name.clone()));
            }
            match level as usize {
                1 => title = text,
                2 => sections.push((name, text)),
                _ => {}
            }
        }
    }
    let events = events.into_iter().map(|e| match e {
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: link(of, &dest_url).into(),
            title,
            id,
        }),
        Event::Start(Tag::BlockQuote(Some(kind))) => {
            let (class, name) = note(kind);
            let open = format!(r#"<div class="hint{class}"><p class="kind">{name}</p>"#);
            Event::Html(open.into())
        }
        Event::End(TagEnd::BlockQuote(Some(_))) => Event::Html("</div>".into()),
        // short commands stay on one line
        Event::Code(code) if code.len() <= 24 => {
            Event::Html(format!(r#"<code class="short">{}</code>"#, esc(&code)).into())
        }
        // wide tables scroll by themselves; the keyboard can reach them
        Event::Start(Tag::Table(_)) => Event::Html(
            r#"<div class="table" tabindex="0" role="region" aria-label="Table"><table>"#.into(),
        ),
        Event::End(TagEnd::Table) => Event::Html("</tbody></table></div>".into()),
        e => e,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    Doc {
        slug: if file == "README" { "" } else { file },
        title,
        sections,
        html: out,
    }
}

async fn full_index(State(state): State<AppState>, headers: HeaderMap) -> Page {
    show(&state, &headers, Version::Full, "").await
}

async fn full_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(page): Path<String>,
) -> Page {
    show(&state, &headers, Version::Full, &page).await
}

async fn minimal_index(State(state): State<AppState>, headers: HeaderMap) -> Page {
    show(&state, &headers, Version::Minimal, "").await
}

async fn minimal_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(page): Path<String>,
) -> Page {
    show(&state, &headers, Version::Minimal, &page).await
}

/// The same page of the other version, or its first page.
fn switch(of: Version, slug: &str) -> String {
    let links = [
        (Version::Full, "Full", "own server"),
        (Version::Minimal, "Minimal", "Discord"),
    ]
    .map(|(v, name, how)| {
        let to = address(v, find(v, slug).map_or("", |d| d.slug));
        let here = if v == of { r#" class="here""# } else { "" };
        format!(r#"<a href="{to}"{here}>{name} <small>{how}</small></a>"#)
    })
    .concat();
    format!(r#"<nav class="versions" aria-label="Version">{links}</nav>"#)
}

fn list(of: Version, slug: &str) -> String {
    let mut out = String::new();
    for (name, docs) in groups(of) {
        let _ = write!(out, "<h2>{name}</h2><ul>");
        for d in docs {
            let here = if d.slug == slug {
                r#" aria-current="page""#
            } else {
                ""
            };
            let title = if d.slug.is_empty() {
                "Overview"
            } else {
                &d.title
            };
            let to = address(of, d.slug);
            let _ = write!(out, r#"<li><a href="{to}"{here}>{}</a></li>"#, esc(title));
        }
        out.push_str("</ul>");
    }
    out
}

async fn show(state: &AppState, headers: &HeaderMap, of: Version, slug: &str) -> Page {
    let me = Signed::find(state, headers).await?;
    let Some(doc) = find(of, slug) else {
        let text = "The documentation has no such page. Look for it under Docs.".to_string();
        return Err(PageError(StatusCode::NOT_FOUND, "Page not found", text));
    };
    let mut contents = String::new();
    if doc.sections.len() > 1 {
        contents.push_str(
            r#"<nav class="contents" aria-label="On this page"><h2>On this page</h2><ul>"#,
        );
        for (id, text) in &doc.sections {
            let _ = write!(contents, r##"<li><a href="#{id}">{}</a></li>"##, esc(text));
        }
        contents.push_str("</ul></nav>");
    }
    // the headings come after the title and introduction
    let (intro, rest) = doc
        .html
        .split_at(doc.html.find("<h2").unwrap_or(doc.html.len()));
    let (switch, list) = (switch(of, slug), list(of, slug));
    let body = format!(
        r#"<div class="wrap docs"><div class="pages">{switch}<details><summary>All pages</summary><nav aria-label="All pages">{list}</nav></details>
<nav class="wide" aria-label="Documentation">{list}</nav></div><article class="guide">{intro}{contents}{rest}</article></div>"#
    );
    let mode = match of {
        Version::Full => "coordbot full",
        Version::Minimal => "coordbot minimal",
    };
    let title = if slug.is_empty() {
        format!("{mode} documentation")
    } else {
        format!("{} | {mode} documentation", doc.title)
    };
    Ok(frame(
        StatusCode::OK,
        me.as_ref(),
        Tab::Docs,
        of,
        &title,
        &body,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_link_between_pages_leads_somewhere() {
        for of in [Version::Full, Version::Minimal] {
            for d in groups(of).iter().flat_map(|(_, docs)| docs) {
                assert!(!d.title.is_empty() && !d.html.contains("[!"), "{}", d.slug);
                for to in d.html.split("href=\"").skip(1) {
                    let to = to.split('"').next().unwrap();
                    if to.starts_with("http") {
                        continue;
                    }
                    let (page, section) = to.split_once('#').unwrap_or((to, ""));
                    let (v, rest) = match page.strip_prefix("/minimal/docs") {
                        Some(rest) => (Version::Minimal, rest),
                        None if page.is_empty() => (of, d.slug),
                        None => (Version::Full, page.strip_prefix("/docs").expect(to)),
                    };
                    let there = find(v, rest.trim_start_matches('/'));
                    let there = there.unwrap_or_else(|| panic!("{}: {to}", d.slug));
                    let id = format!("id=\"{section}\"");
                    assert!(
                        section.is_empty() || there.html.contains(&id),
                        "{}: {to}",
                        d.slug
                    );
                }
            }
        }
    }

    #[test]
    fn headings_get_the_ids_github_gives_them() {
        assert_eq!(
            anchor("`coordbot` or `uv` isn't found"),
            "coordbot-or-uv-isnt-found".replace("`", "")
        );
        assert_eq!(anchor("What's next"), "whats-next");
    }
}
