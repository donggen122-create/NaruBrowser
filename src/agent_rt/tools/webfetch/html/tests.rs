use super::*;
use std::time::{Duration, Instant};

fn base() -> Url {
    Url::parse("https://example.com/dir/page.html").unwrap()
}

fn md(html: &str) -> String {
    to_markdown(html, &base(), false).markdown
}

fn md_images(html: &str) -> String {
    to_markdown(html, &base(), true).markdown
}

#[test]
fn headings_paragraphs_breaks_and_emphasis() {
    assert_eq!(
        md("<h1>Title</h1><p>Hello <b>big</b> <i>wide</i> <s>old</s> world</p>"),
        "# Title\n\nHello **big** *wide* ~~old~~ world"
    );
    assert_eq!(md("<h3>Three</h3><H6>Six</H6>"), "### Three\n\n###### Six");
    assert_eq!(md("a<br>b<br/>c"), "a  \nb  \nc");
    // White space inside the emphasis goes outside of it.
    assert_eq!(md("<b>bold </b>x"), "**bold** x");
    assert_eq!(md("x<b> </b>y"), "x y");
    assert_eq!(md("<b>a<b>b</b></b>"), "**ab**");
    assert_eq!(md("<p>one<p>two"), "one\n\ntwo");
    assert_eq!(md("<div>a</div><div>b</div>c"), "a\n\nb\n\nc");
    // Runs of white space are one space, blank lines are one.
    assert_eq!(md("<p>  a \n\n\t b  </p>\n\n\n<p>c</p>"), "a b\n\nc");
    assert_eq!(md("<h2>a<br>b</h2>"), "## a b");
}

#[test]
fn code_and_pre() {
    assert_eq!(
        md("<p>use <code>x::y()</code> here</p>"),
        "use `x::y()` here"
    );
    assert_eq!(md("<code>a`b</code>"), "``a`b``");
    assert_eq!(md("<code>`a</code>"), "`` `a ``");
    assert_eq!(
        md("<pre><code class=\"language-rust\">fn main() {\n    run();\n}\n</code></pre>"),
        "```rust\nfn main() {\n    run();\n}\n```"
    );
    assert_eq!(md("<pre>\n a  b\n\n c</pre>"), "```\n a  b\n\n c\n```");
    // A fence longer than any run of backticks in the code.
    assert_eq!(md("<pre>```\nx\n```</pre>"), "````\n```\nx\n```\n````");
    assert_eq!(md("<pre>  \n</pre><p>after</p>"), "after");
}

#[test]
fn lists_nest_and_number() {
    assert_eq!(
        md("<ul><li>a</li><li>b<ul><li>c</li><li>d</li></ul></li></ul>"),
        "- a\n- b\n  - c\n  - d"
    );
    assert_eq!(
        md("<ol start=\"3\"><li>x</li><li>y</li></ol>"),
        "3. x\n4. y"
    );
    assert_eq!(md("<ul><li>a<li>b</ul>"), "- a\n- b");
    assert_eq!(
        md("<ol><li>one<ul><li>in</li></ul></li><li>two</li></ol>"),
        "1. one\n   - in\n2. two"
    );
    assert_eq!(md("<ul></ul><ul><li> </li></ul>"), "");
    assert_eq!(md("<ul>text<li>item</li></ul>"), "- text\n- item");
}

#[test]
fn quotes_rules_and_tables() {
    assert_eq!(
        md("<blockquote><p>q1</p><p>q2</p></blockquote>"),
        "> q1\n>\n> q2"
    );
    assert_eq!(
        md("<blockquote>a<blockquote>b</blockquote></blockquote>"),
        "> a\n>\n> > b"
    );
    assert_eq!(md("<p>a</p><hr><p>b</p>"), "a\n\n---\n\nb");
    assert_eq!(
        md("<table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2|x</td></tr><tr><td>3</td></tr></tbody></table>"),
        "| A | B |\n| --- | --- |\n| 1 | 2\\|x |\n| 3 |  |"
    );
    assert_eq!(
        md("<table><caption>Sizes</caption><tr><td>S<td>M</table>"),
        "Sizes\n\n| S | M |\n| --- | --- |"
    );
    // A table with a list in it, or a table in it, is read cell by cell.
    assert_eq!(
        md("<table><tr><td><ul><li>x</li></ul></td><td>y</td></tr></table>"),
        "- x\n\ny"
    );
    assert_eq!(
        md("<table><tr><td>outer<table><tr><td>in</td></tr></table></td></tr></table>"),
        "outer\n\n| in |\n| --- |"
    );
}

#[test]
fn links_become_absolute_and_dangerous_ones_keep_their_text() {
    assert_eq!(
        md("<a href=\"/x?a=1&amp;b=2\">root</a> <a href='../up'>up</a> <a href=sub/p.html>sub</a>"),
        "[root](https://example.com/x?a=1&b=2) [up](https://example.com/up) \
         [sub](https://example.com/dir/sub/p.html)"
    );
    assert_eq!(
        md("<a href=\"//cdn.example.org/a\">proto</a> <a href=\"https://o.example/p\">abs</a>"),
        "[proto](https://cdn.example.org/a) [abs](https://o.example/p)"
    );
    for dangerous in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        " java\tscript:alert(1)",
        "&#106;avascript:alert(1)",
        "data:text/html,<b>x</b>",
        "vbscript:msgbox(1)",
        "file:///C:/Windows/win.ini",
        "#top",
        "",
    ] {
        assert_eq!(
            md(&format!("<a href=\"{dangerous}\">click</a>")),
            "click",
            "{dangerous:?}"
        );
    }
    assert_eq!(md("<a>no address</a>"), "no address");
    assert_eq!(
        md("<a href=\"mailto:a@b.example\">mail</a>"),
        "[mail](mailto:a@b.example)"
    );
    // A `>` inside a quoted value does not end the tag; parentheses and
    // brackets cannot end the link.
    assert_eq!(
        md("<a href='x>y' title=\"a>b\">T</a>"),
        "[T](https://example.com/dir/x%3Ey)"
    );
    assert_eq!(
        md("<a href=\"/p(1)\">[t]</a>"),
        "[[t]](https://example.com/p%281%29)"
    );
    assert_eq!(
        md("<a href=\"/c\"><div>T1</div><div>T2</div></a>"),
        "[T1 T2](https://example.com/c)"
    );
    assert_eq!(
        md("<h2><a href=\"/x\">Sec</a></h2>"),
        "## [Sec](https://example.com/x)"
    );
    // An empty link is gone, a link in a link is only one link.
    assert_eq!(md("a<a href=\"/x\"> </a>b"), "a b");
    assert_eq!(
        md("<a href=\"/o\">x<a href=\"/i\">y</a></a>"),
        "[xy](https://example.com/o)"
    );
}

#[test]
fn images_only_when_asked_for() {
    let page = "<p>a <img src=\"/i.png\" alt=\"pic\"> b</p>";
    assert_eq!(md(page), "a b");
    assert_eq!(md_images(page), "a ![pic](https://example.com/i.png) b");
    assert_eq!(
        md_images("<a href=\"/x\"><img src=\"i.png\"></a>"),
        "[![](https://example.com/dir/i.png)](https://example.com/x)"
    );
    // An image that is no address on the web is left out.
    assert_eq!(
        md_images("<img src=\"data:image/png;base64,AAAA\" alt=\"d\">"),
        ""
    );
    assert_eq!(md_images("<img alt=\"none\">"), "");
    assert_eq!(md("<a href=\"/x\"><img src=\"i.png\" alt=\"ic\"></a>"), "");
}

#[test]
fn what_is_not_content_is_dropped_and_the_title_is_kept_apart() {
    let page = "<!doctype html><html><head><meta charset=utf-8><title> A &amp; B \n </title>\
        <style>p { color: red }</style><script>var a = \"<b>x</b>\";</script></head>\
        <body><noscript>enable js</noscript><template><p>t</p></template>\
        <svg><g><text>s</text></g><svg><text>n</text></svg>after-inner</svg>\
        <iframe>fallback</iframe><select><option>o</option></select>\
        <textarea>typed <b>text</textarea><p>shown</p><script src=x />tail</body></html>";
    let converted = to_markdown(page, &base(), false);
    assert_eq!(converted.title.as_deref(), Some("A & B"));
    assert_eq!(converted.markdown, "shown\n\ntail");
    assert!(!converted.cut);
    // Only the first title counts and a title is never shown in the text.
    let two = to_markdown(
        "<title>One</title><p>x</p><title>Two</title>",
        &base(),
        false,
    );
    assert_eq!(two.title.as_deref(), Some("One"));
    assert_eq!(two.markdown, "x");
    assert_eq!(to_markdown("<p>x</p>", &base(), false).title, None);
    // A head that is never closed ends where the body begins.
    assert_eq!(md("<head><title>T</title><p>text"), "text");
    assert_eq!(md("<head>plain text"), "plain text");
}

#[test]
fn character_references_are_decoded() {
    assert_eq!(
        md("<p>a &amp; b &lt;c&gt; &copy; &#65;&#x42; &nbsp;x &bogus; &amp</p>"),
        "a & b <c> © AB x &bogus; &"
    );
    assert_eq!(
        md("&#0;&#xD800;&#1114112;&#x110000;"),
        "\u{fffd}\u{fffd}\u{fffd}\u{fffd}"
    );
    assert_eq!(md("&eacute;&mdash;&hellip;&euro;"), "é—…€");
    // `&amp` without a `;` is only decoded in text, not in an address.
    assert_eq!(
        md("<a href=\"/x?a=1&amp=2\">t</a>"),
        "[t](https://example.com/x?a=1&amp=2)"
    );
    assert_eq!(md("&"), "&");
    assert_eq!(md("&#"), "&#");
    assert_eq!(md("&#x"), "&#x");
}

#[test]
fn comments_cdata_and_stray_signs() {
    assert_eq!(md("a<!-- hidden <b>x</b> -->b"), "ab");
    assert_eq!(md("a<!-->b<!--->c"), "abc");
    assert_eq!(md("a<!-- never ends <p>b"), "a");
    assert_eq!(md("a<![CDATA[<b>raw</b>]]>z"), "a<b>raw</b>z");
    assert_eq!(md("a<![CDATA[never ends"), "anever ends");
    assert_eq!(
        md("<?xml version=\"1.0\"?><p>x</p><!DOCTYPE html>y"),
        "x\n\ny"
    );
    assert_eq!(md("1 < 2 and x <= y > z"), "1 < 2 and x <= y > z");
    assert_eq!(md("a </ b>c</>d"), "a cd");
    assert_eq!(md("a<"), "a<");
    assert_eq!(md("a</"), "a");
    // A tag that does not end ends the page, as in a browser.
    assert_eq!(md("a <b"), "a");
    assert_eq!(md("<p>a</p><a href=\"/x"), "a");
}

#[test]
fn unmatched_and_misplaced_tags_do_no_harm() {
    assert_eq!(md("</div></p></b>text</li></td>"), "text");
    assert_eq!(md("<b><i>x</b>y</i>"), "***x***y");
    assert_eq!(md("<p><b>a<p>b"), "**a**\n\nb");
    assert_eq!(md("<ul><li>a</ul>b</ul>"), "- a\n\nb");
    assert_eq!(md("<td>cell</td><tr>row</tr>"), "cell\n\nrow");
    assert_eq!(
        md("<custom-card><p>in</p></custom-card>after"),
        "in\n\nafter"
    );
    assert_eq!(
        md("<span><div>block in span</div></span>x"),
        "block in span\n\nx"
    );
}

fn deep(open: &str, close: &str, count: usize, inner: &str) -> String {
    format!("{}{inner}{}", open.repeat(count), close.repeat(count))
}

#[test]
fn hostile_input_ends_and_gives_something() {
    let huge_attr = format!("<a href=\"{}\">t</a>", "x".repeat(200_000));
    let cases: Vec<String> = vec![
        "<".repeat(10_000),
        "<a ".repeat(10_000),
        "<a href=\"".repeat(1_000),
        "<!--".repeat(10_000),
        "<![CDATA[".repeat(10_000),
        "</".repeat(10_000),
        "&#".repeat(10_000),
        "&amp".repeat(10_000),
        "<p>".repeat(100_000),
        "</p>".repeat(100_000),
        "<td>".repeat(50_000),
        "<table>".repeat(5_000),
        "<li>".repeat(50_000),
        deep("<div>", "</div>", 50_000, "deep"),
        deep("<ul><li>", "</li></ul>", 5_000, "deep"),
        deep("<blockquote>", "</blockquote>", 5_000, "deep"),
        deep("<b>", "</b>", 5_000, "deep"),
        deep("<a href=/x>", "</a>", 5_000, "deep"),
        deep("<span>", "</span>", 50_000, "deep"),
        deep("<table><tr><td>", "</td></tr></table>", 3_000, "deep"),
        "<script>".repeat(10_000),
        "<script>x</script".repeat(10_000),
        "<svg>".repeat(10_000),
        "<title>".repeat(1_000),
        "<pre>".repeat(10_000),
        "\0\u{1}\u{ffff}<\0a\0>".repeat(1_000),
        "<a\n\t\r =\"\" '' ==> ".repeat(2_000),
        "<img src=a alt=\"".repeat(1_000),
        huge_attr,
        "x".repeat(1_000_000),
        " ".repeat(1_000_000),
        "한글 <b>굵게</b> \u{a0}\u{200b}".repeat(10_000),
    ];
    for case in &cases {
        let converted = to_markdown(case, &base(), true);
        assert!(converted.markdown.len() <= MAX_MARKDOWN_BYTES + 4096);
    }
}

#[test]
fn pseudo_random_pages_never_panic() {
    let pieces = [
        "<",
        ">",
        "</",
        "/>",
        "<a ",
        "<a href=\"",
        "\"",
        "'",
        "=",
        "<!--",
        "-->",
        "<![CDATA[",
        "]]>",
        "<p>",
        "</p>",
        "<b>",
        "</i>",
        "<li>",
        "<ul>",
        "</ul>",
        "<table>",
        "<tr>",
        "<td>",
        "</table>",
        "<pre>",
        "</pre>",
        "<script>",
        "</script>",
        "<title>",
        "</title>",
        "<head>",
        "<svg>",
        "</svg>",
        "<img src=x alt=y>",
        "<h1>",
        "<blockquote>",
        "&amp;",
        "&#x",
        "&",
        "text",
        " ",
        "\n",
        "한",
        "<br>",
        "<hr>",
        "<ol start=9>",
        "<code>",
        "`",
        "|",
        "[",
        "](",
    ];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    for _ in 0..600 {
        let mut page = String::new();
        for _ in 0..(next() % 80) {
            page.push_str(pieces[next() % pieces.len()]);
        }
        let _ = to_markdown(&page, &base(), next() % 2 == 0);
    }
}

#[test]
fn the_markdown_is_cut_at_its_limit_even_when_links_make_it_larger() {
    let long_base = Url::parse(&format!("https://example.com/{}/", "p".repeat(1_500))).unwrap();
    let page = "<a href=x>y</a> ".repeat(200_000);
    let converted = to_markdown(&page, &long_base, false);
    assert!(converted.cut);
    assert!(converted.markdown.len() <= MAX_MARKDOWN_BYTES + 4096);
    assert!(converted.markdown.len() > MAX_MARKDOWN_BYTES / 2);
    let small = to_markdown("<p>small</p>", &long_base, false);
    assert!(!small.cut);
}

fn best_of_two(page: &str) -> Duration {
    (0..2)
        .map(|_| {
            let started = Instant::now();
            let converted = to_markdown(page, &base(), true);
            std::hint::black_box(&converted);
            started.elapsed()
        })
        .min()
        .unwrap()
}

/// The time of eight times the input is not much more than eight times the
/// time of the input: nothing about the page makes the work grow faster.
#[test]
fn the_work_grows_linearly_with_the_input() {
    type Shape = (&'static str, Box<dyn Fn(usize) -> String>);
    let shapes: Vec<Shape> = vec![
        (
            "text with inline tags",
            Box::new(|n| "word <b>bold</b> <a href=/x>link</a> &amp; ".repeat(n)),
        ),
        ("unclosed paragraphs", Box::new(|n| "<p>para ".repeat(n))),
        (
            "unmatched end tags",
            Box::new(|n| format!("<b>{}", "</i></td></p>".repeat(n))),
        ),
        (
            "unterminated tags",
            Box::new(|n| format!("x{}", "<a ".repeat(n))),
        ),
        ("comment openers", Box::new(|n| "<!--".repeat(n))),
        (
            "list items",
            Box::new(|n| format!("<ul>{}</ul>", "<li>item ".repeat(n))),
        ),
        ("nested divs", Box::new(|n| "<div>".repeat(n))),
        (
            "nested quotes",
            Box::new(|n| format!("{}{}", "<blockquote>".repeat(n), "q ".repeat(n))),
        ),
        ("nested lists", Box::new(|n| "<ul><li>".repeat(n))),
        (
            "table cells",
            Box::new(|n| format!("<table><tr>{}</table>", "<td>c ".repeat(n))),
        ),
        (
            "table rows",
            Box::new(|n| format!("<table>{}</table>", "<tr><td>a<td>b".repeat(n))),
        ),
        (
            "many scripts",
            Box::new(|n| "<script>if (a < b) {}</script>t ".repeat(n)),
        ),
        ("references", Box::new(|n| "&amp;&#65;&bogus;&".repeat(n))),
        ("pre blocks", Box::new(|n| "<pre>a\nb</pre>".repeat(n))),
    ];
    for (name, make) in &shapes {
        // About 100 KiB and 800 KiB.
        let probe = make(1).len().max(1);
        let small = make(100 * 1024 / probe + 1);
        let large = make(800 * 1024 / probe + 1);
        let t_small = best_of_two(&small);
        let t_large = best_of_two(&large);
        assert!(
            t_large <= t_small * 24 + Duration::from_millis(200),
            "{name}: {t_small:?} for {} bytes but {t_large:?} for {} bytes",
            small.len(),
            large.len()
        );
    }
}
