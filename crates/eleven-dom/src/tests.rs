use crate::*;

fn names(dom: &Dom, root: NodeId) -> Vec<String> {
    dom.descendants(root)
        .filter_map(|n| dom.element(n).map(|e| e.local_name().to_owned()))
        .collect()
}

fn max_depth(dom: &Dom) -> usize {
    dom.descendants(dom.document())
        .map(|n| dom.depth(n))
        .max()
        .unwrap_or(0)
}

#[test]
fn parses_basic_document() {
    let dom = parse_html("<!DOCTYPE html><title>T</title><p class=a>Hi <b>there</b></p>");
    assert_eq!(
        names(&dom, dom.document()),
        ["html", "head", "title", "body", "p", "b"]
    );
    assert_eq!(dom.text_content(dom.document()), "THi there");
    assert_eq!(dom.quirks, Quirks::NoQuirks);
}

#[test]
fn quirks_mode_without_doctype() {
    assert_eq!(parse_html("<p>x").quirks, Quirks::Quirks);
}

#[test]
fn adjacent_text_is_merged() {
    let dom = parse_html("<body>a&amp;b&lt;c");
    let body = dom
        .descendants(dom.document())
        .find(|n| dom.element(*n).is_some_and(|e| e.local_name() == "body"))
        .unwrap();
    assert_eq!(dom.children(body).count(), 1);
    assert_eq!(dom.text_content(body), "a&b<c");
}

#[test]
fn attributes_are_readable() {
    let dom = parse_html("<a href='/x?a=1&amp;b=2' data-k=v>l</a>");
    let a = dom
        .descendants(dom.document())
        .find(|n| dom.element(*n).is_some_and(|e| e.local_name() == "a"))
        .unwrap();
    let e = dom.element(a).unwrap();
    assert_eq!(e.attr("href"), Some("/x?a=1&b=2"));
    assert_eq!(e.attr("data-k"), Some("v"));
    assert_eq!(e.attr("missing"), None);
}

#[test]
fn serialization_escapes_text_and_attributes() {
    let dom = parse_html("<body><p title=\"a&quot;b&amp;c\">1 &lt; 2 &amp; 3 &gt; 0</p>");
    let body = dom
        .descendants(dom.document())
        .find(|n| dom.element(*n).is_some_and(|e| e.local_name() == "body"))
        .unwrap();
    assert_eq!(
        dom.inner_html(body),
        "<p title=\"a&quot;b&amp;c\">1 &lt; 2 &amp; 3 &gt; 0</p>"
    );
}

#[test]
fn script_and_style_text_is_not_escaped() {
    let dom = parse_html("<body><script>if (a < b && c) {}</script><style>a>b{}</style>");
    let body = dom
        .descendants(dom.document())
        .find(|n| dom.element(*n).is_some_and(|e| e.local_name() == "body"))
        .unwrap();
    assert_eq!(
        dom.inner_html(body),
        "<script>if (a < b && c) {}</script><style>a>b{}</style>"
    );
}

#[test]
fn void_elements_have_no_end_tag() {
    let dom = parse_html("<body><br><img src=x><input value=y>");
    let body = dom
        .descendants(dom.document())
        .find(|n| dom.element(*n).is_some_and(|e| e.local_name() == "body"))
        .unwrap();
    assert_eq!(
        dom.inner_html(body),
        "<br><img src=\"x\"><input value=\"y\">"
    );
}

#[test]
fn serialize_parse_roundtrip_is_stable() {
    let src = "<!DOCTYPE html><html><head><title>x</title></head><body><div id=\"a\"><p>t &amp; u</p><!--c--></div></body></html>";
    let once = parse_html(src).outer_html(parse_html(src).document());
    let d2 = parse_html(&once);
    assert_eq!(d2.outer_html(d2.document()), once);
}

#[test]
fn template_contents_are_serialized() {
    let dom = parse_html("<body><template><p>in</p></template>");
    let body = dom
        .descendants(dom.document())
        .find(|n| dom.element(*n).is_some_and(|e| e.local_name() == "body"))
        .unwrap();
    assert_eq!(dom.inner_html(body), "<template><p>in</p></template>");
}

#[test]
fn fragment_parsing() {
    let (dom, frag) = parse_html_fragment("<li>a</li><li>b</li>", "ul");
    assert_eq!(dom.inner_html(frag), "<li>a</li><li>b</li>");
}

#[test]
fn invalid_utf8_bytes_do_not_panic() {
    let dom = parse_html_bytes(b"<p>ok \xff\xfe end</p>");
    assert!(dom.text_content(dom.document()).contains("ok"));
}

// ---- reparenting guards ---------------------------------------------------

fn el(dom: &mut Dom, name: &str) -> NodeId {
    use html5ever::{ns, LocalName, QualName};
    dom.create_element(
        QualName::new(None, ns!(html), LocalName::from(name)),
        Vec::new(),
    )
}

#[test]
fn append_into_self_is_rejected() {
    let mut dom = Dom::new();
    let a = el(&mut dom, "div");
    assert_eq!(dom.append_child(a, a), Err(DomError::HierarchyRequest));
}

#[test]
fn append_ancestor_into_descendant_is_rejected() {
    let mut dom = Dom::new();
    let (a, b, c) = (el(&mut dom, "a"), el(&mut dom, "b"), el(&mut dom, "c"));
    dom.append_child(a, b).unwrap();
    dom.append_child(b, c).unwrap();
    assert_eq!(dom.append_child(c, a), Err(DomError::HierarchyRequest));
    assert_eq!(
        dom.insert_before(c, a, None),
        Err(DomError::HierarchyRequest)
    );
    // Tree is unchanged and still acyclic.
    assert_eq!(dom.parent(c), Some(b));
    assert_eq!(dom.descendants(a).count(), 2);
}

#[test]
fn text_nodes_cannot_have_children() {
    let mut dom = Dom::new();
    let t = dom.create_text("x");
    let d = el(&mut dom, "div");
    assert_eq!(dom.append_child(t, d), Err(DomError::InvalidParent));
}

#[test]
fn insert_before_and_move() {
    let mut dom = Dom::new();
    let p = el(&mut dom, "p");
    let (a, b, c) = (el(&mut dom, "a"), el(&mut dom, "b"), el(&mut dom, "c"));
    dom.append_child(p, a).unwrap();
    dom.append_child(p, b).unwrap();
    dom.insert_before(p, c, Some(a)).unwrap();
    assert_eq!(names(&dom, p), ["c", "a", "b"]);
    dom.append_child(p, c).unwrap(); // move to end
    assert_eq!(names(&dom, p), ["a", "b", "c"]);
    assert_eq!(dom.insert_before(p, a, Some(p)), Err(DomError::NotFound));
}

#[test]
fn descendants_cap_is_enforced() {
    let mut dom = Dom::new();
    let root = el(&mut dom, "ul");
    for _ in 0..100 {
        let li = el(&mut dom, "li");
        dom.append_child(root, li).unwrap();
    }
    assert_eq!(dom.descendants_capped(root, 10).count(), 10);
    assert_eq!(dom.descendants(root).count(), 100);
}

// ---- deep nesting ----------------------------------------------------------

#[test]
fn parser_flattens_deep_nesting() {
    let n = 5000;
    let html = format!("{}x{}", "<div>".repeat(n), "</div>".repeat(n));
    let dom = parse_html(&html);
    assert!(
        max_depth(&dom) <= MAX_PARSE_DEPTH + 1,
        "depth {} exceeds cap",
        max_depth(&dom)
    );
    assert!(dom.text_content(dom.document()).contains('x'));
}

#[test]
fn deep_api_tree_serializes_and_drops_without_recursion() {
    let mut dom = Dom::new();
    let mut parent = dom.document();
    for _ in 0..10_000 {
        let d = el(&mut dom, "div");
        dom.append_child(parent, d).unwrap();
        parent = d;
    }
    let html = dom.outer_html(dom.document());
    assert!(html.starts_with("<div><div>"));
    assert_eq!(dom.descendants(dom.document()).count(), 10_000);
    drop(dom);
}

// ---- selectors -------------------------------------------------------------

const PAGE: &str = r#"<!DOCTYPE html><html><body>
<nav id="top" class="menu main"><a href="/a" class="x">A</a><a href="/b">B</a></nav>
<div class="box"><p>one</p><p class="x">two</p><p>three</p><span></span></div>
<ul><li>1</li><li>2</li><li>3</li><li>4</li></ul>
<input type="text" name="q" value="v"><input type="checkbox" name="c">
</body></html>"#;

fn texts(dom: &Dom, ids: Vec<NodeId>) -> Vec<String> {
    ids.into_iter().map(|n| dom.text_content(n)).collect()
}

fn all(dom: &Dom, sel: &str) -> Vec<NodeId> {
    dom.query_selector_all(dom.document(), sel).unwrap()
}

#[test]
fn select_by_tag_id_class() {
    let dom = parse_html(PAGE);
    assert_eq!(all(&dom, "a").len(), 2);
    assert_eq!(all(&dom, "#top").len(), 1);
    assert_eq!(all(&dom, ".x").len(), 2);
    assert_eq!(all(&dom, "nav.menu.main").len(), 1);
    assert_eq!(all(&dom, ".nope").len(), 0);
}

#[test]
fn select_combinators() {
    let dom = parse_html(PAGE);
    assert_eq!(texts(&dom, all(&dom, "nav > a")), ["A", "B"]);
    assert_eq!(texts(&dom, all(&dom, ".box p")), ["one", "two", "three"]);
    assert_eq!(texts(&dom, all(&dom, "p + p")), ["two", "three"]);
    assert_eq!(texts(&dom, all(&dom, "p ~ span")), [""]);
}

#[test]
fn select_attributes() {
    let dom = parse_html(PAGE);
    assert_eq!(all(&dom, "[href]").len(), 2);
    assert_eq!(all(&dom, "a[href='/b']").len(), 1);
    assert_eq!(all(&dom, "a[href^='/']").len(), 2);
    assert_eq!(all(&dom, "input[type=checkbox]").len(), 1);
    assert_eq!(all(&dom, "input[name$='q']").len(), 1);
}

#[test]
fn select_structural_pseudos() {
    let dom = parse_html(PAGE);
    assert_eq!(texts(&dom, all(&dom, "li:first-child")), ["1"]);
    assert_eq!(texts(&dom, all(&dom, "li:last-child")), ["4"]);
    assert_eq!(texts(&dom, all(&dom, "li:nth-child(2n)")), ["2", "4"]);
    assert_eq!(texts(&dom, all(&dom, "li:nth-child(odd)")), ["1", "3"]);
    assert_eq!(all(&dom, "span:empty").len(), 1);
    assert_eq!(all(&dom, "html:root").len(), 1);
    assert_eq!(texts(&dom, all(&dom, "p:not(.x)")), ["one", "three"]);
    assert_eq!(all(&dom, ":is(a, li)").len(), 6);
    assert_eq!(all(&dom, "div:has(> p.x)").len(), 1);
}

#[test]
fn selector_lists_keep_document_order() {
    let dom = parse_html(PAGE);
    assert_eq!(
        texts(&dom, all(&dom, "li, a")),
        ["A", "B", "1", "2", "3", "4"]
    );
}

#[test]
fn query_selector_returns_first_or_none() {
    let dom = parse_html(PAGE);
    let first = dom.query_selector(dom.document(), "p").unwrap().unwrap();
    assert_eq!(dom.text_content(first), "one");
    assert_eq!(dom.query_selector(dom.document(), "table").unwrap(), None);
}

#[test]
fn matches_and_closest() {
    let dom = parse_html(PAGE);
    let a = dom.query_selector(dom.document(), "a.x").unwrap().unwrap();
    assert!(dom.matches(a, "nav a").unwrap());
    assert!(!dom.matches(a, "div a").unwrap());
    let nav = dom.closest(a, "nav").unwrap().unwrap();
    assert_eq!(dom.element(nav).unwrap().attr("id"), Some("top"));
    assert_eq!(dom.closest(a, "table").unwrap(), None);
}

#[test]
fn invalid_selectors_are_errors_not_panics() {
    let dom = parse_html(PAGE);
    for bad in ["", "div >", "[", ":hover", "a:nth-child(", "::before", "#"] {
        assert!(
            dom.query_selector_all(dom.document(), bad).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn class_matching_is_case_insensitive_only_in_quirks_mode() {
    let quirks = parse_html("<p class=Foo>x");
    assert_eq!(
        quirks
            .query_selector_all(quirks.document(), ".foo")
            .unwrap()
            .len(),
        1
    );
    let standards = parse_html("<!DOCTYPE html><p class=Foo>x");
    assert_eq!(
        standards
            .query_selector_all(standards.document(), ".foo")
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn selection_is_scoped_to_root_subtree() {
    let dom = parse_html(PAGE);
    let ul = dom.query_selector(dom.document(), "ul").unwrap().unwrap();
    assert_eq!(dom.query_selector_all(ul, "li").unwrap().len(), 4);
    assert_eq!(dom.query_selector_all(ul, "p").unwrap().len(), 0);
}

// ---- extraction ------------------------------------------------------------

fn u(s: &str) -> url::Url {
    url::Url::parse(s).unwrap()
}

#[test]
fn readable_text_drops_scripts_and_separates_blocks() {
    let dom = parse_html(
        "<html><head><title>T</title><style>p{}</style></head><body><h1>Head</h1>\
         <p>one   two\n three</p><script>x()</script><p>four <b>five</b></p><br>six\
         <pre>  keep\n   this</pre></body></html>",
    );
    assert_eq!(
        dom.readable_text(dom.document()),
        "Head\none two three\nfour five\n\nsix\n  keep\n   this"
    );
}

#[test]
fn links_resolve_dedupe_and_skip_non_http() {
    let dom = parse_html(
        "<base href='/docs/'><a href='a.html'>A</a><a href='/root'> Root  link </a>\
         <a href='https://other.test/x?y=1#f'>X</a><a href='a.html'>dup</a>\
         <a href='#top'>top</a><a href='javascript:void(0)'>js</a><a href='mailto:a@b.c'>m</a>\
         <area href='map.html'><a>nohref</a><a href=''>empty</a>",
    );
    let links = dom.extract_links(&u("https://site.test/page/index.html"));
    let urls: Vec<&str> = links.iter().map(|l| l.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://site.test/docs/a.html",
            "https://site.test/root",
            "https://other.test/x?y=1#f",
            "https://site.test/docs/map.html",
        ]
    );
    assert_eq!(links[1].text, "Root link");
}

#[test]
fn markdown_basic_structure() {
    let dom = parse_html(
        "<body><h1>Title</h1><p>Hello <strong>bold</strong> and <em>it</em> with \
         <a href='/x'>a link</a> and <code>code</code>.</p><h2>Sub</h2>\
         <ul><li>one</li><li>two<ul><li>nested</li></ul></li></ul>\
         <ol><li>first</li><li>second</li></ol><hr><blockquote><p>quoted</p></blockquote>\
         <img src='/i.png' alt='pic'></body>",
    );
    let md = dom.to_markdown(dom.document(), &u("https://s.test/"));
    assert_eq!(
        md,
        "# Title\n\nHello **bold** and *it* with [a link](https://s.test/x) and `code`.\n\n\
         ## Sub\n\n- one\n- two\n  - nested\n\n1. first\n2. second\n\n---\n\n> quoted\n\n\
         ![pic](https://s.test/i.png)"
    );
}

#[test]
fn markdown_code_blocks_tables_and_skips() {
    let dom = parse_html(
        "<body><script>bad()</script><pre><code class='language-rust'>fn main() {}\n</code></pre>\
         <table><tr><th>A</th><th>B|C</th></tr><tr><td>1</td><td>2</td></tr></table></body>",
    );
    let md = dom.to_markdown(dom.document(), &u("https://s.test/"));
    assert_eq!(
        md,
        "```rust\nfn main() {}\n```\n\n| A | B\\|C |\n| --- | --- |\n| 1 | 2 |"
    );
}

#[test]
fn markdown_survives_pathological_depth() {
    let mut dom = Dom::new();
    let mut parent = dom.document();
    for _ in 0..3000 {
        let d = el(&mut dom, "div");
        dom.append_child(parent, d).unwrap();
        parent = d;
    }
    let t = dom.create_text("deep");
    dom.append_child(parent, t).unwrap();
    let md = dom.to_markdown(dom.document(), &u("https://s.test/"));
    assert!(md.len() < 100); // depth-limited, no stack overflow
}
