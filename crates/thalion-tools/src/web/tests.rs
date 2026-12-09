use super::*;

#[test]
fn t16_extracts_an_article_title_paragraphs_and_ordinary_link_labels() {
    let input = r#"<!doctype html>
<html><head><title>City &amp; Library</title><meta charset="UTF-8">
<style>.edition { color: blue; }</style></head>
<body><nav>Site menu</nav><p>General opening page</p>
<article><h1>Reading room</h1>
<!-- Editorial note that should not appear. -->
<p>Tuesday&nbsp; hours: <a href="/calendar" title="Hours > summary">Visit schedule</a>.</p>
<STYLE>figcaption { color: green; }</STYLE>
<script>console.log("Colour preference");</script>
<p>Entry is free.<br>Bring your card.</p>
<template><p>Suggested layout</p></template></article>
<footer>Contact desk</footer></body></html>"#;
    assert_eq!(
        extract_article(input).unwrap(),
        "City & Library\n\nReading room\n\nTuesday hours: Visit schedule.\n\nEntry is free.\nBring your card."
    );
}

#[test]
fn t16_ordinary_utf8_body_whitespace_entities_and_incomplete_markup_stay_plain() {
    assert_eq!(
        extract_article("\u{feff}<h2>冬季</h2><p> Hours &#x2014; café &amp; &#50; floors.</p><style>unfinished styles")
            .unwrap(),
        "冬季\n\nHours — café & 2 floors."
    );
    assert_eq!(
        extract_article("<p>Plans for today</p><p title=\"Unfinished attribute").unwrap(),
        "Plans for today"
    );
    assert_eq!(
        extract_article("<script>console.log('OK')</script>").unwrap(),
        ""
    );
}

#[test]
fn t16_only_unambiguous_utf8_declarations_are_supported() {
    assert!(utf8_content_type("text/html; Charset = \"UTF-8\""));
    assert!(utf8_content_type("text/html"));
    assert!(!utf8_content_type("text/html; charset=windows-1252"));
    assert!(!utf8_content_type(
        "text/html; charset=utf-8; charset=UTF-8"
    ));
    assert!(!utf8_content_type("text/html; charset"));
    for html in [
        r#"<meta charset="iso-8859-1"><p>Library</p>"#,
        r#"<meta content="text/html; charset=windows-1252" http-equiv=Content-Type><p>Library</p>"#,
        "<p>Library\0</p>",
    ] {
        assert_eq!(extract_article(html), Err(UnsupportedCharset));
    }
    assert_eq!(
        extract_article(
            r#"<meta HTTP-EQUIV='content-type' content='text/html; Charset=UTF-8'><p>Library</p>"#
        )
        .unwrap(),
        "Library"
    );
}

#[test]
fn t16_unclosed_title_and_explicitly_hidden_markup_are_not_article_text() {
    assert_eq!(
        extract_article("<p>Visible opening.</p><title>Unfinished title <p>Other markup").unwrap(),
        "Visible opening."
    );
    assert_eq!(
        extract_article(
            r#"<article><p>Introduction</p><div hidden><div>Internal draft</div>
            Unpublished draft</div><p aria-hidden="true">Editorial label</p>
            <p>Published text</p></article>"#
        )
        .unwrap(),
        "Introduction\n\nPublished text"
    );
}
