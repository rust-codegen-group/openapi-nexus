//! Check the generator's source layout before comparing *or* refreshing a
//! snapshot. No formatting, rewriting, or subprocesses run on the SDK path.

use std::path::Path;

pub(super) fn check(path: &Path, source: &str) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let name = name.strip_suffix(".golden").unwrap_or(name);
    let Some((_, ext @ ("rs" | "go" | "java" | "kt"))) = name.rsplit_once('.') else {
        return;
    };
    if let Err((line, reason)) = validate(ext, source) {
        panic!(
            "{}:{line}: generated source layout: {reason}",
            path.display()
        );
    }
}

fn validate(ext: &str, source: &str) -> Result<(), (usize, &'static str)> {
    if source.is_empty() || source.starts_with('\n') {
        return Err((1, "expected a nonempty first line"));
    }
    let mut lines = source.split_terminator('\n').enumerate().peekable();
    let mut previous_blank = false;
    let mut statement_indent = 0;
    let mut last = 0;
    while let Some((index, line)) = lines.next() {
        last = index + 1;
        if line.contains('\r') {
            return Err((last, "use LF line endings"));
        }
        if line.ends_with(char::is_whitespace) {
            return Err((last, "trailing whitespace"));
        }
        if line.is_empty() && previous_blank {
            return Err((last, "consecutive blank lines"));
        }
        let text = line.trim_start_matches([' ', '\t']);
        let indent = &line[..line.len() - text.len()];
        if ext == "go" {
            if indent.contains(' ') {
                return Err((last, "indent Go with tabs"));
            }
        } else {
            // Javadoc and KDoc align each interior star with the first star
            // in the opening `/**`, one space past the block indentation.
            let doc = matches!(ext, "java" | "kt")
                && (text == "*" || text == "*/" || text.starts_with("* "));
            if indent.contains('\t') || indent.len() % 4 != usize::from(doc) {
                return Err((last, "expected four-space indentation"));
            }
        }
        let continuation = match ext {
            "rs" => text.starts_with("&& ") || text.starts_with("|| "),
            "java" | "kt" => text
                .strip_prefix('.')
                .is_some_and(|s| s.starts_with(char::is_alphabetic)),
            _ => false,
        };
        if continuation {
            if indent.len() <= statement_indent {
                return Err((
                    last,
                    "indent continuations past the start of the expression",
                ));
            }
        } else {
            statement_indent = indent.len();
        }
        if ext != "rs"
            && text.starts_with("package ")
            && (!indent.is_empty()
                || !previous_blank
                || lines.peek().is_some_and(|(_, next)| !next.is_empty()))
        {
            return Err((
                last,
                "separate the top-level package declaration with blank lines",
            ));
        }
        previous_blank = line.is_empty();
    }
    if previous_blank || !source.ends_with('\n') {
        return Err((last, "expected exactly one final newline"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_target_indentation_and_documentation() {
        check(Path::new("lib.rs"), "// SDK\n\nfn f() {\n    *x = 1;\n}\n");
        check(
            Path::new("api.go.golden"),
            "// SDK\n\npackage api\n\nfunc f() {\n\trun()\n}\n",
        );
        for name in ["Client.java", "Client.kt"] {
            check(
                Path::new(name),
                "/**\n * Note\n *\n */\n    /**\n     * Note\n     */\n",
            );
        }
        check(Path::new("README.md.golden"), "Markdown hard break  \n");
    }

    #[test]
    fn reports_the_first_bad_line_without_normalizing_the_input() {
        for (ext, source, bad_line) in [
            ("go", "", 1),
            ("kt", "\n// SDK\n", 1),
            ("rs", "// SDK\r\n", 1),
            ("kt", "// SDK\n// \n", 2),
            ("java", "// SDK\n\n\nclass X {}\n", 3),
            ("rs", "// SDK\n    foo\n     && bar\n", 3),
            ("rs", "    if a\n        && b\n    && c {\n", 3),
            ("kt", "    val request = builder\n    .build()\n", 2),
            ("rs", "// SDK\n\tfoo\n", 2),
            ("java", "/**\n  * Misaligned\n */\n", 2),
            ("kt", "// SDK\n\npackage sdk\nclass X\n", 3),
            ("go", "// SDK\n\t  mixed\n", 2),
            ("go", "// SDK\n\n", 2),
            ("rs", "// SDK\nmod x;", 2),
        ] {
            assert_eq!(validate(ext, source).unwrap_err().0, bad_line, "{source:?}");
        }
    }

    #[test]
    #[should_panic(expected = "choice.go.golden:2: generated source layout: indent Go with tabs")]
    fn selected_source_files_get_the_same_check() {
        check(Path::new("choice.go.golden"), "// SDK\n    invalid\n");
    }
}
