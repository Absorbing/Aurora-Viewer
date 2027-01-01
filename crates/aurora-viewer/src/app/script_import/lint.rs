//! Local checks for script drafts. The simulator remains the compiler.
use aurora_i18n::tr;
use aurora_net::scripts::MAX_SOURCE;

pub(super) struct Issue {
    pub line: usize,
    pub message: String,
    pub error: bool,
}

// Keep token locations in the original text. Ignore braces, separators and
// escaped quotes in literals and comments. Do not treat vector <> as brackets.
pub(super) fn check(source: &str) -> Vec<Issue> {
    let mut issues: Vec<Issue> = Vec::new();
    let mut report = |line, message: &str, error| {
        if issues.len() == 64 && error && issues.iter().all(|i| !i.error) {
            issues.pop();
        }
        if issues.len() < 64 {
            issues.push(Issue {
                line,
                message: message.to_owned(),
                error,
            });
        }
    };
    if source.trim().is_empty() || source.len() > MAX_SOURCE || source.contains('\0') {
        report(1, tr!("lsl-import-invalid"), true);
        return issues;
    }
    let mut chars = source.chars().peekable();
    let mut line = 1;
    let mut stack = Vec::new();
    let mut last = ' ';
    let mut word = String::new();
    let mut default_state = false;
    let catalog = crate::lsl_keywords::current();
    let mut native = None;
    let mut calls: Vec<(usize, &str, usize, usize, bool)> = Vec::new();
    let mut directives = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
            last = c;
            continue;
        }
        default_state |= word == "default";
        if !word.is_empty() {
            native = catalog.entry(&word).filter(|e| {
                matches!(
                    catalog.word(&e.name),
                    Some(crate::lsl_keywords::Group::Function | crate::lsl_keywords::Group::Event)
                )
            });
        }
        word.clear();
        match c {
            '\n' => {
                line += 1;
                continue;
            }
            c if c.is_whitespace() => continue,
            '/' if chars.next_if_eq(&'/').is_some() => {
                if chars.by_ref().any(|v| v == '\n') {
                    line += 1;
                }
                continue;
            }
            '/' if chars.next_if_eq(&'*').is_some() => {
                let start = line;
                loop {
                    match chars.next() {
                        None => {
                            report(start, tr!("lsl-lint-comment"), true);
                            break;
                        }
                        Some('*') if chars.next_if_eq(&'/').is_some() => break,
                        Some('\n') => line += 1,
                        _ => {}
                    }
                }
                continue;
            }
            '"' => {
                let start = line;
                loop {
                    match chars.next() {
                        None => {
                            report(start, tr!("lsl-lint-string"), true);
                            break;
                        }
                        Some('"') => break,
                        Some('\\') => {
                            if chars.next() == Some('\n') {
                                line += 1;
                            }
                        }
                        Some('\n') => line += 1,
                        _ => {}
                    }
                }
            }
            '#' => {
                directives = true;
                report(line, tr!("lsl-lint-directive"), false);
                if chars.by_ref().any(|v| v == '\n') {
                    line += 1;
                }
                continue;
            }
            '(' => {
                stack.push((')', line));
                if let Some(entry) = native {
                    calls.push((stack.len(), entry.signature.as_str(), line, 0, false));
                }
            }
            ',' | '<' | '>' => {
                if let Some((depth, _, _, count, uncertain)) = calls.last_mut()
                    && *depth == stack.len()
                {
                    if c == ',' {
                        *count += 1;
                    } else {
                        *uncertain = true;
                    }
                }
            }
            '[' => stack.push((']', line)),
            '{' => stack.push(('}', line)),
            ')' | ']' | '}' => {
                if calls.last().is_some_and(|call| call.0 == stack.len())
                    && let Some((_, signature, at, commas, false)) = calls.pop()
                    && !directives
                    && c == ')'
                    && let Some((_, args)) = signature.split_once('(')
                    && let Some(args) = args.strip_suffix(')')
                {
                    let expected = if args.trim().is_empty() { 0 } else { args.split(',').count() };
                    let actual = if last == '(' { 0 } else { 1 + commas };
                    if expected != actual {
                        report(at, &format!("{}  {signature}", tr!("lsl-lint-args")), false);
                    }
                }
                if stack.pop().is_none_or(|(end, _)| end != c) {
                    report(line, tr!("lsl-lint-bracket"), !directives);
                } else if c == '}' && !matches!(last, ';' | '{' | '}') {
                    report(line, tr!("lsl-lint-semi"), false);
                }
            }
            ';' if last == '=' => report(line, tr!("lsl-lint-value"), !directives),
            _ => {}
        }
        native = None;
        last = c;
    }
    for (_, at) in stack.into_iter().rev() {
        report(at, tr!("lsl-lint-bracket"), !directives);
    }
    if !default_state && !directives {
        report(1, tr!("lsl-lint-state"), false);
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsl_lint_ignores_quoted_and_commented_code() {
        assert!(check("default { // ]\nstate_entry(){llOwnerSay(\"\\\"}\"); /* ) */} }").is_empty());
        assert!(check("default {state_entry(){ vector a = <1, 2, 3>; }}").is_empty());
    }

    #[test]
    fn lsl_lint_understands_calls_lists_vectors_and_nested_arguments() {
        assert!(check("default{ state_entry(){ llSay(0,llList2CSV([1,2])); llSetPos(<1,2,3>); }}").is_empty());
        assert!(
            check("default{ state_entry(){ llSay(0); }}")
                .iter()
                .any(|i| i.message.contains("llSay"))
        );
    }
    #[test]
    fn lsl_lint_points_to_source_lines_and_separates_warnings() {
        let issues = check("default { state_entry(){\ninteger x = ;\nllResetScript() } }");
        assert_eq!(issues.len(), 2);
        assert!(issues[0].error && issues[0].line == 2);
        assert!(!issues[1].error && issues[1].line == 3);
        for source in ["", "default {", "default { ]", "\n/*", "\"bad", "a\0b"] {
            assert!(check(source).iter().any(|e| e.error));
        }
    }
}
