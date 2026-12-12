//! Doc comments whose reading javac makes slow or endless: the formatter
//! finishes each in time linear in its size, printing it as written when the
//! reading can't be bounded. Each input takes well under a second in a debug
//! build, and minutes (or forever) at quadratic cost.

use std::sync::mpsc;
use std::time::Duration;

use jolt_formatter::FormatOptions;

mod common;

/// How long a test input may take, far more than linear work needs.
const LIMIT: Duration = Duration::from_secs(20);

/// Formats a class whose method `m` has the doc comment `comment` (with its
/// indentation and line breaks), failing when that takes longer than
/// [`LIMIT`].
fn format_in_time(comment: &str) -> String {
    format_file_in_time(format!("class C {{\n{comment}\n    void m() {{}}\n}}\n"))
}

/// Formats `source`, failing when that takes longer than [`LIMIT`].
fn format_file_in_time(source: String) -> String {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(common::format(&source, FormatOptions::default()));
    });
    receive
        .recv_timeout(LIMIT)
        .expect("formatting finishes in time")
}

/// javac's Markdown scanner never ends on a last line of list markers with
/// a space after them (it pushes a list item without reading a character).
#[test]
fn list_markers_that_end_a_comment() {
    for markers in ["+ + ", "* * ", "1. 1. ", "- - - "] {
        let formatted = format_in_time(&format!("    /// {markers}"));
        assert!(
            formatted.contains(&format!("/// {}", markers.trim_end())),
            "{formatted}"
        );
    }
}

/// A line of many quote or list markers is matched against javac's line
/// patterns once for each marker.
#[test]
fn many_markers_on_a_line() {
    for marker in [">", "> ", "- ", "1. "] {
        let formatted = format_in_time(&format!("    /// {} text", marker.repeat(100_000)));
        assert!(formatted.contains("text"), "{marker}");
    }
}

/// A Markdown paragraph on one long line is filled one word at a time.
#[test]
fn long_markdown_line() {
    let formatted = format_in_time(&format!("    /// {}", "word ".repeat(400_000)));
    assert!(formatted.lines().count() > 10_000);
}

/// Each nested HTML list indents its items further; the indentation stops
/// growing at a bound, so the output stays linear in the input and the
/// indentation never overflows.
#[test]
fn deeply_nested_html_lists() {
    let depth = 11_000;
    let comment = format!(
        "    /** {}item{} */",
        "<ul><li>".repeat(depth),
        "</li></ul>".repeat(depth)
    );
    let formatted = format_in_time(&comment);
    assert!(formatted.len() < comment.len() * 30, "{}", formatted.len());
}

/// A line with a long indentation and many text nodes between inline tags:
/// each text node asks whether it starts its line, which must not rescan the
/// indentation.
#[test]
fn many_text_nodes_after_a_long_indentation() {
    let n = 80_000;
    let comment = format!(
        "    /**\n     * heading\n     *{}{}\n     */",
        " ".repeat(n),
        "a {@code x} ".repeat(n)
    );
    let formatted = format_in_time(&comment);
    assert!(formatted.contains("{@code x}"));
}

/// Many tables, each holding an unclosed `<pre>`: the search for each
/// `</pre>` stays inside its table.
#[test]
fn unclosed_pre_in_many_tables() {
    let formatted = format_in_time(&format!(
        "    /** {} */",
        "<table><pre></table> ".repeat(80_000)
    ));
    assert!(formatted.contains("<table><pre></table>"));
}

/// Text after malformed HTML that used most of the reading's budget: the
/// plain text scan fails the reading instead of scanning the same text again
/// for each character.
#[test]
fn plain_text_after_a_spent_budget() {
    let n = 256_000;
    let formatted = format_in_time(&format!(
        "    /** {}{}{} */",
        "a".repeat(n / 14),
        "<!--".repeat(8),
        "b".repeat(n)
    ));
    assert!(formatted.contains("<!--"));
}

/// Each doc comment before `package` asks whether the file declares a type
/// (which makes it a file header), and the answer is found once per file.
#[test]
fn many_header_comments_before_many_imports() {
    let count = 20_000;
    let source = format!(
        "{}package p;\n{}class C {{}}\n",
        "/** Header. */\n".repeat(count),
        "import a.B;\n".repeat(count),
    );
    let formatted = format_file_in_time(source);
    assert_eq!(formatted.matches("/** Header. */").count(), count);
}

/// Each `///` run in a long expression asks whether it documents a
/// declaration, which the walk up from the token after it answers without
/// visiting the expression's nesting each time.
#[test]
fn many_doc_line_comments_in_a_long_expression() {
    let count = 40_000;
    let source = format!(
        "class C {{\n    int m() {{\n        return 1{};\n    }}\n}}\n",
        "\n/// text\n+ 1".repeat(count),
    );
    let formatted = format_file_in_time(source);
    assert_eq!(formatted.matches("/// text").count(), count);
}

/// A reference's type arguments nest as deep as the source makes them; the
/// check reads a bounded depth of them, so it can't run out of stack.
#[test]
fn deeply_nested_type_arguments_in_a_reference() {
    let depth = 100_000;
    let comment = format!(
        "    /** @see {}X{} */",
        "X<".repeat(depth),
        ">".repeat(depth)
    );
    let formatted = format_in_time(&comment);
    assert!(formatted.contains("@see X<X<"), "{formatted}");
}

/// A paragraph line indented by more tab columns than a `u16` counts: the
/// layout's column count saturates rather than overflowing.
#[test]
fn paragraph_line_indented_by_many_tabs() {
    let tabs = "\t".repeat(16_384);
    let formatted = format_in_time(&format!("    ///text\n    ///{tabs}more"));
    assert!(formatted.contains("more"), "{formatted}");
}

/// Many words before a long run of no-break spaces, which are text to
/// javac: finding the paragraph's last word doesn't rescan the run.
#[test]
fn many_words_before_many_no_break_spaces() {
    let words = "word ".repeat(50_000);
    let spaces = "\u{a0}".repeat(50_000);
    let formatted = format_in_time(&format!("    ///{words}{spaces}"));
    assert!(formatted.contains("word"), "{formatted}");
}
