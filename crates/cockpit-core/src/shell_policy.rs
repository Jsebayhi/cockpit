use serde::{Deserialize, Serialize};

pub const MAX_SHELL_RULE_BYTES: usize = 256;
pub const MAX_SHELL_RULE_TOKENS: usize = 8;
pub const MAX_SHELL_COMMAND_BYTES: usize = 16_384;

pub const SHELL_ALLOW_PREFIX: &str = "shell:";
pub const SHELL_ASK_PREFIX: &str = "?shell:";
pub const SHELL_DENY_PREFIX: &str = "!shell:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellRuleDecision {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellRule {
    pub decision: ShellRuleDecision,
    pub tokens: Vec<String>,
    pub canonical: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellEvalResult {
    AutoApprove,
    AutoReject { matched_rule: String },
    Prompt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellEvalTrace {
    pub decision: ShellEvalResult,
    pub matched_rule: Option<String>,
    pub unwrapped_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellSuggestion {
    pub display_command: String,
    pub unwrapped_dir: Option<String>,
    pub tokens: Vec<String>,
    pub default_prefix_len: usize,
    pub suggested_rules: Vec<String>,
}

#[must_use]
pub fn is_shell_rule(rule: &str) -> bool {
    split_rule_tag(rule.trim()).is_some()
}

#[must_use]
pub fn shell_rule_prefix_key(rule: &str) -> Option<String> {
    let trimmed = rule.trim();
    let (_, rest) = split_rule_tag(trimmed)?;
    let mut parts = rest.split([' ', '\t']).filter(|s| !s.is_empty());
    let first = parts.next()?;
    let norm_first = binary_basename(first).to_ascii_lowercase();
    let mut out = vec![norm_first];
    for part in parts {
        out.push(part.to_owned());
    }
    Some(out.join(" "))
}

fn split_rule_tag(trimmed: &str) -> Option<(ShellRuleDecision, &str)> {
    if trimmed.len() >= SHELL_DENY_PREFIX.len()
        && trimmed
            .get(..SHELL_DENY_PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(SHELL_DENY_PREFIX))
    {
        return trimmed
            .get(SHELL_DENY_PREFIX.len()..)
            .map(|rest| (ShellRuleDecision::Deny, rest));
    }
    if trimmed.len() >= SHELL_ASK_PREFIX.len()
        && trimmed
            .get(..SHELL_ASK_PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(SHELL_ASK_PREFIX))
    {
        return trimmed
            .get(SHELL_ASK_PREFIX.len()..)
            .map(|rest| (ShellRuleDecision::Ask, rest));
    }
    if trimmed.len() >= SHELL_ALLOW_PREFIX.len()
        && trimmed
            .get(..SHELL_ALLOW_PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(SHELL_ALLOW_PREFIX))
    {
        return trimmed
            .get(SHELL_ALLOW_PREFIX.len()..)
            .map(|rest| (ShellRuleDecision::Allow, rest));
    }
    None
}

fn tag_str(decision: ShellRuleDecision) -> &'static str {
    match decision {
        ShellRuleDecision::Allow => SHELL_ALLOW_PREFIX,
        ShellRuleDecision::Ask => SHELL_ASK_PREFIX,
        ShellRuleDecision::Deny => SHELL_DENY_PREFIX,
    }
}

fn is_forbidden_rule_char(ch: char) -> bool {
    if ch.is_control() {
        return true;
    }
    if ch.is_whitespace() && ch != ' ' && ch != '\t' {
        return true;
    }
    matches!(
        ch,
        ';' | '|'
            | '&'
            | '$'
            | '`'
            | '<'
            | '>'
            | '('
            | ')'
            | '{'
            | '}'
            | '\n'
            | '\r'
            | '\0'
            | '\\'
            | '\''
            | '"'
    )
}

#[must_use]
pub fn parse_shell_rule(raw: &str) -> Option<ShellRule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SHELL_RULE_BYTES {
        return None;
    }
    let (decision, body) = split_rule_tag(trimmed)?;
    if body.chars().any(is_forbidden_rule_char) {
        return None;
    }
    let tokens: Vec<String> = body
        .split([' ', '\t'])
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() || tokens.len() > MAX_SHELL_RULE_TOKENS {
        return None;
    }
    let canonical = format!("{}{}", tag_str(decision), tokens.join(" "));
    if canonical.len() > MAX_SHELL_RULE_BYTES {
        return None;
    }
    Some(ShellRule {
        decision,
        tokens,
        canonical,
    })
}

#[must_use]
pub fn normalize_shell_rule(raw: &str) -> Option<String> {
    parse_shell_rule(raw).map(|r| r.canonical)
}

fn binary_basename(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RawToken {
    Word(String),
    AndAnd,
    Pipe,
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn match_safe_redirect_len(tail: &str) -> Option<usize> {
    for candidate in ["2>&1", "2>/dev/null"] {
        if let Some(rest) = tail.strip_prefix(candidate) {
            if rest.is_empty() || rest.starts_with([' ', '\t', '|', '&']) {
                return Some(candidate.len());
            }
        }
    }
    None
}

fn has_non_ascii_whitespace(s: &str) -> bool {
    s.chars().any(|c| c.is_whitespace() && !c.is_ascii())
}

fn tokenize_raw(command: &str) -> Option<Vec<RawToken>> {
    if command.is_empty() || command.len() > MAX_SHELL_COMMAND_BYTES {
        return None;
    }
    if command.contains(['\n', '\r', '\0']) || has_non_ascii_whitespace(command) {
        return None;
    }
    let mut tokens = Vec::new();
    let mut chars = command.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if ch == '&' {
            if let Some((_, '&')) = chars.peek().copied() {
                chars.next();
                tokens.push(RawToken::AndAnd);
                continue;
            }
            return None;
        }
        if ch == '|' {
            if let Some((_, '|')) = chars.peek().copied() {
                return None;
            }
            tokens.push(RawToken::Pipe);
            continue;
        }
        if matches!(ch, ';' | '(' | ')' | '{' | '}' | '<' | '>' | '`') {
            return None;
        }
        if ch == '2' {
            let tail = command.get(idx..)?;
            if let Some(len) = match_safe_redirect_len(tail) {
                for _ in 0..len.saturating_sub(1) {
                    chars.next();
                }
                continue;
            }
        }
        let mut word = String::new();
        let mut in_single = false;
        let mut in_double = false;
        let mut current = Some(ch);
        while let Some(c) = current {
            if !in_single && !in_double {
                if matches!(c, ' ' | '\t' | '|' | '&') {
                    if c == '|' {
                        if let Some((_, '|')) = chars.peek().copied() {
                            return None;
                        }
                        tokens.push(RawToken::Word(std::mem::take(&mut word)));
                        tokens.push(RawToken::Pipe);
                    } else if c == '&' {
                        if let Some((_, '&')) = chars.peek().copied() {
                            chars.next();
                            tokens.push(RawToken::Word(std::mem::take(&mut word)));
                            tokens.push(RawToken::AndAnd);
                        } else {
                            return None;
                        }
                    } else {
                        tokens.push(RawToken::Word(std::mem::take(&mut word)));
                    }
                    break;
                }
                if matches!(c, ';' | '(' | ')' | '{' | '}' | '<' | '>' | '`' | '$') {
                    return None;
                }
                if c == '\'' {
                    in_single = true;
                } else if c == '"' {
                    in_double = true;
                } else if c == '\\' {
                    let (_, escaped) = chars.next()?;
                    word.push(escaped);
                } else {
                    word.push(c);
                }
            } else if in_single {
                if c == '\'' {
                    in_single = false;
                } else {
                    word.push(c);
                }
            } else if c == '"' {
                in_double = false;
            } else if c == '$' || c == '`' {
                return None;
            } else if c == '\\' {
                let (_, escaped) = chars.next()?;
                word.push(escaped);
            } else {
                word.push(c);
            }
            if let Some((_, next_c)) = chars.next() {
                current = Some(next_c);
            } else {
                if in_single || in_double {
                    return None;
                }
                tokens.push(RawToken::Word(std::mem::take(&mut word)));
                current = None;
            }
        }
    }
    if tokens.is_empty() {
        return None;
    }
    Some(tokens)
}

fn normalize_lexical_path(base: &str, target: &str) -> Option<String> {
    if target.is_empty() || target == "-" || target.starts_with('~') || target.contains('$') {
        return None;
    }
    let combined = if target.starts_with('/') {
        target.to_owned()
    } else {
        format!("{}/{target}", base.trim_end_matches('/'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop()?;
        } else {
            parts.push(seg);
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn is_within_workspace(dir: &str, workspace_cwd: &str) -> bool {
    let base = workspace_cwd.trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    if dir == base {
        return true;
    }
    dir.strip_prefix(base)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[must_use]
pub fn parse_shell_pipeline(
    command: &str,
    session_cwd: Option<&str>,
) -> Option<(Vec<Vec<String>>, Option<String>)> {
    let raw_tokens = tokenize_raw(command.trim())?;
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut first_delim_is_and = false;
    let mut current: Vec<String> = Vec::new();
    for tok in raw_tokens {
        match tok {
            RawToken::Word(w) => current.push(w),
            RawToken::AndAnd | RawToken::Pipe => {
                if current.is_empty() {
                    return None;
                }
                if segments.is_empty() {
                    first_delim_is_and = matches!(tok, RawToken::AndAnd);
                }
                segments.push(std::mem::take(&mut current));
            }
        }
    }
    if current.is_empty() {
        return None;
    }
    segments.push(current);

    let mut unwrapped_dir = None;
    if segments.len() >= 2 && first_delim_is_and {
        let is_cd = segments
            .first()
            .is_some_and(|s| s.len() == 2 && s.first().is_some_and(|w| w == "cd"));
        if is_cd {
            let target = segments.first().and_then(|s| s.get(1)).cloned()?;
            let cwd = session_cwd?;
            let resolved = normalize_lexical_path(cwd, &target)?;
            if !is_within_workspace(&resolved, cwd) {
                return None;
            }
            unwrapped_dir = Some(resolved);
            segments.remove(0);
        }
    }

    for seg in &segments {
        if seg.is_empty() {
            return None;
        }
        if let Some(first) = seg.first() {
            if is_env_assignment(first) {
                return None;
            }
        }
    }
    Some((segments, unwrapped_dir))
}

fn rule_matches_segment(rule: &ShellRule, segment: &[String]) -> bool {
    if segment.len() < rule.tokens.len() {
        return false;
    }
    rule.tokens
        .iter()
        .zip(segment.iter())
        .enumerate()
        .all(|(idx, (r, s))| {
            if idx == 0 {
                binary_basename(r).eq_ignore_ascii_case(binary_basename(s))
            } else {
                r == s
            }
        })
}

#[must_use]
pub fn evaluate_shell_command(
    command: &str,
    rules: &[String],
    session_cwd: Option<&str>,
) -> ShellEvalResult {
    trace_shell_command(command, rules, session_cwd).decision
}

#[must_use]
pub fn trace_shell_command(
    command: &str,
    rules: &[String],
    session_cwd: Option<&str>,
) -> ShellEvalTrace {
    let mut parsed_rules = Vec::new();
    let mut has_coarse_shell = false;
    for raw in rules {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("shell") {
            has_coarse_shell = true;
            continue;
        }
        if let Some(rule) = parse_shell_rule(trimmed) {
            parsed_rules.push(rule);
        }
    }

    let has_deny_or_ask = parsed_rules
        .iter()
        .any(|r| matches!(r.decision, ShellRuleDecision::Deny | ShellRuleDecision::Ask));

    let Some((segments, unwrapped_dir)) = parse_shell_pipeline(command, session_cwd) else {
        if has_coarse_shell && !has_deny_or_ask {
            return ShellEvalTrace {
                decision: ShellEvalResult::AutoApprove,
                matched_rule: Some("shell".to_owned()),
                unwrapped_dir: None,
            };
        }
        return ShellEvalTrace {
            decision: ShellEvalResult::Prompt,
            matched_rule: None,
            unwrapped_dir: None,
        };
    };

    for rule in parsed_rules
        .iter()
        .filter(|r| r.decision == ShellRuleDecision::Deny)
    {
        if segments.iter().any(|seg| rule_matches_segment(rule, seg)) {
            return ShellEvalTrace {
                decision: ShellEvalResult::AutoReject {
                    matched_rule: rule.canonical.clone(),
                },
                matched_rule: Some(rule.canonical.clone()),
                unwrapped_dir,
            };
        }
    }

    for rule in parsed_rules
        .iter()
        .filter(|r| r.decision == ShellRuleDecision::Ask)
    {
        if segments.iter().any(|seg| rule_matches_segment(rule, seg)) {
            return ShellEvalTrace {
                decision: ShellEvalResult::Prompt,
                matched_rule: Some(rule.canonical.clone()),
                unwrapped_dir,
            };
        }
    }

    if has_coarse_shell {
        return ShellEvalTrace {
            decision: ShellEvalResult::AutoApprove,
            matched_rule: Some("shell".to_owned()),
            unwrapped_dir,
        };
    }

    let allow_rules: Vec<&ShellRule> = parsed_rules
        .iter()
        .filter(|r| r.decision == ShellRuleDecision::Allow)
        .collect();
    if allow_rules.is_empty() {
        return ShellEvalTrace {
            decision: ShellEvalResult::Prompt,
            matched_rule: None,
            unwrapped_dir,
        };
    }

    let mut first_match: Option<String> = None;
    for seg in &segments {
        let matched = allow_rules
            .iter()
            .filter(|r| rule_matches_segment(r, seg))
            .max_by_key(|r| r.tokens.len());
        let Some(rule) = matched else {
            return ShellEvalTrace {
                decision: ShellEvalResult::Prompt,
                matched_rule: None,
                unwrapped_dir,
            };
        };
        if first_match.is_none() {
            first_match = Some(rule.canonical.clone());
        }
    }

    ShellEvalTrace {
        decision: ShellEvalResult::AutoApprove,
        matched_rule: first_match,
        unwrapped_dir,
    }
}

fn is_subcommand_like_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('-')
        && !token.contains(['/', '.', '='])
        && !token.chars().all(|c| c.is_ascii_digit())
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn default_prefix_len_for_tokens(tokens: &[String]) -> usize {
    if tokens.is_empty() {
        return 0;
    }
    let cap = 3.min(tokens.len());
    let mut len = 1;
    while len < cap {
        let Some(tok) = tokens.get(len) else {
            break;
        };
        if is_subcommand_like_token(tok) {
            len = len.saturating_add(1);
        } else {
            break;
        }
    }
    len
}

#[must_use]
pub fn suggest_shell_rules(command: &str, session_cwd: Option<&str>) -> ShellSuggestion {
    let display_command = command.trim().to_owned();
    let Some((segments, unwrapped_dir)) = parse_shell_pipeline(&display_command, session_cwd)
    else {
        return ShellSuggestion {
            display_command,
            unwrapped_dir: None,
            tokens: Vec::new(),
            default_prefix_len: 0,
            suggested_rules: Vec::new(),
        };
    };
    let Some(primary) = segments.first() else {
        return ShellSuggestion {
            display_command,
            unwrapped_dir,
            tokens: Vec::new(),
            default_prefix_len: 0,
            suggested_rules: Vec::new(),
        };
    };
    let tokens: Vec<String> = primary
        .iter()
        .take(MAX_SHELL_RULE_TOKENS)
        .cloned()
        .collect();
    let default_prefix_len = default_prefix_len_for_tokens(&tokens);
    let mut suggested_rules = Vec::new();
    if segments.len() == 1 {
        for len in (1..=tokens.len()).rev() {
            if let Some(slice) = tokens.get(..len) {
                let candidate = format!("{SHELL_ALLOW_PREFIX}{}", slice.join(" "));
                if let Some(normalized) = normalize_shell_rule(&candidate) {
                    suggested_rules.push(normalized);
                }
            }
        }
    }
    ShellSuggestion {
        display_command,
        unwrapped_dir,
        tokens,
        default_prefix_len,
        suggested_rules,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_shell_rule_handles_case_and_rejects_metachars() {
        assert_eq!(
            normalize_shell_rule("SHELL: git   status"),
            Some("shell:git status".to_owned())
        );
        assert_eq!(
            normalize_shell_rule("?Shell: cargo test"),
            Some("?shell:cargo test".to_owned())
        );
        assert_eq!(
            normalize_shell_rule("!SHELL: git push --force"),
            Some("!shell:git push --force".to_owned())
        );
        assert_eq!(normalize_shell_rule("shell:"), None);
        assert_eq!(normalize_shell_rule("shell:   "), None);
        assert_eq!(normalize_shell_rule("shell:git;rm"), None);
        assert_eq!(normalize_shell_rule("shell:git | head"), None);
        assert_eq!(normalize_shell_rule("shell:git $(whoami)"), None);
        assert_eq!(normalize_shell_rule("shell:git 'foo'"), None);
        assert_eq!(normalize_shell_rule("shell:1 2 3 4 5 6 7 8 9"), None);
        assert_eq!(
            normalize_shell_rule("shell:bash"),
            Some("shell:bash".to_owned())
        );
        assert_eq!(
            normalize_shell_rule("shell:/usr/bin/python3"),
            Some("shell:/usr/bin/python3".to_owned())
        );
        assert_eq!(
            normalize_shell_rule("shell:git -c core.pager=sh"),
            Some("shell:git -c core.pager=sh".to_owned())
        );
        assert_eq!(
            normalize_shell_rule("!shell:bash"),
            Some("!shell:bash".to_owned())
        );
        assert_eq!(
            normalize_shell_rule("?shell:python3"),
            Some("?shell:python3".to_owned())
        );
    }

    #[test]
    fn precedence_deny_over_ask_over_coarse_over_allow() {
        let rules = vec![
            "shell:git".to_owned(),
            "shell".to_owned(),
            "?shell:git push".to_owned(),
            "!shell:git push --force".to_owned(),
        ];
        assert_eq!(
            evaluate_shell_command("git status", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("git push origin main", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("git push --force origin main", &rules, None),
            ShellEvalResult::AutoReject {
                matched_rule: "!shell:git push --force".to_owned()
            }
        );
    }

    #[test]
    fn pipeline_requires_every_segment_allowed_and_rejects_unsafe_syntax() {
        let rules = vec!["shell:git status".to_owned(), "shell:head".to_owned()];
        assert_eq!(
            evaluate_shell_command("git status | head -n 5", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("git status 2>&1 | head -n 5", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("git status && rm -rf /", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("git status; ls", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("FOO=bar git status", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("git status > out.txt", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo $(id)", &["shell:echo".to_owned()], None),
            ShellEvalResult::Prompt
        );
    }

    #[test]
    fn unparseable_respects_coarse_only_and_fails_closed_with_deny_or_ask() {
        let rules_with_deny = vec!["shell".to_owned(), "!shell:rm".to_owned()];
        assert_eq!(
            evaluate_shell_command("echo ok; rm -rf /", &rules_with_deny, None),
            ShellEvalResult::Prompt
        );
        let rules_with_ask = vec!["shell".to_owned(), "?shell:rm".to_owned()];
        assert_eq!(
            evaluate_shell_command("echo ok; rm -rf /", &rules_with_ask, None),
            ShellEvalResult::Prompt
        );
        let rules_coarse_only = vec!["shell".to_owned()];
        assert_eq!(
            evaluate_shell_command("echo ok; ls", &rules_coarse_only, None),
            ShellEvalResult::AutoApprove
        );
    }

    #[test]
    fn cd_unwrap_stays_within_workspace() {
        let rules = vec!["shell:cargo test".to_owned()];
        let trace = trace_shell_command(
            "cd crates/cockpit-core && cargo test",
            &rules,
            Some("/repo"),
        );
        assert_eq!(trace.decision, ShellEvalResult::AutoApprove);
        assert_eq!(
            trace.unwrapped_dir.as_deref(),
            Some("/repo/crates/cockpit-core")
        );

        let escaped = trace_shell_command("cd ../outside && cargo test", &rules, Some("/repo"));
        assert_eq!(escaped.decision, ShellEvalResult::Prompt);
        assert_eq!(escaped.unwrapped_dir, None);
    }

    #[test]
    fn user_rules_allow_any_binary_without_hard_blocks() {
        let rules = vec![
            "shell:python3".to_owned(),
            "shell:bash".to_owned(),
            "shell:git".to_owned(),
            "shell:find".to_owned(),
        ];
        assert_eq!(
            evaluate_shell_command("git -c core.sshCommand=custom status", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("find . -delete", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("python3 -c 'print(1)'", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("bash -c 'echo hi'", &rules, None),
            ShellEvalResult::AutoApprove
        );
    }

    #[test]
    fn suggest_shell_rules_uses_generic_subcommand_heuristic() {
        let git = suggest_shell_rules("git status --short", None);
        assert_eq!(git.default_prefix_len, 2);
        assert_eq!(git.tokens, vec!["git", "status", "--short"]);
        assert_eq!(
            git.suggested_rules.first().map(String::as_str),
            Some("shell:git status --short")
        );

        let dc = suggest_shell_rules("docker compose up -d", None);
        assert_eq!(dc.default_prefix_len, 3);

        let ls = suggest_shell_rules("ls -la src", None);
        assert_eq!(ls.default_prefix_len, 1);

        let py = suggest_shell_rules("python3 script.py", None);
        assert_eq!(py.default_prefix_len, 1);
        assert!(!py.suggested_rules.is_empty());

        let custom = suggest_shell_rules("mytool deploy staging --dry-run", None);
        assert_eq!(custom.default_prefix_len, 3);
    }

    #[test]
    fn prefix_key_extracts_normalized_body() {
        assert_eq!(
            shell_rule_prefix_key("shell:git status"),
            Some("git status".to_owned())
        );
        assert_eq!(
            shell_rule_prefix_key("?shell:git status"),
            Some("git status".to_owned())
        );
        assert_eq!(
            shell_rule_prefix_key("!shell:git status"),
            Some("git status".to_owned())
        );
        assert_eq!(
            shell_rule_prefix_key("shell:git   status"),
            Some("git status".to_owned())
        );
        assert_eq!(shell_rule_prefix_key("shell:"), None);
        assert_eq!(shell_rule_prefix_key("shell:   "), None);
        assert_eq!(shell_rule_prefix_key("shell"), None);
    }

    #[test]
    fn binary_basename_matches_full_path_rules() {
        let rules = vec!["!shell:rm".to_owned()];
        assert_eq!(
            evaluate_shell_command("/usr/bin/rm foo.txt", &rules, None),
            ShellEvalResult::AutoReject {
                matched_rule: "!shell:rm".to_owned()
            }
        );
        let allow_rules = vec!["shell:git status".to_owned()];
        assert_eq!(
            evaluate_shell_command("/usr/bin/git status", &allow_rules, None),
            ShellEvalResult::AutoApprove
        );
    }

    #[test]
    fn coarse_shell_approves_unless_user_adds_deny_or_ask() {
        let coarse_only = vec!["shell".to_owned()];
        assert_eq!(
            evaluate_shell_command("python3 script.py", &coarse_only, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("python3.12 script.py", &coarse_only, None),
            ShellEvalResult::AutoApprove
        );
        let with_ask = vec!["shell".to_owned(), "?shell:python3".to_owned()];
        assert_eq!(
            evaluate_shell_command("python3 script.py", &with_ask, None),
            ShellEvalResult::Prompt
        );
        let with_deny = vec!["shell".to_owned(), "!shell:rm".to_owned()];
        assert_eq!(
            evaluate_shell_command("rm -rf /tmp/foo", &with_deny, None),
            ShellEvalResult::AutoReject {
                matched_rule: "!shell:rm".to_owned()
            }
        );
    }

    #[test]
    fn is_shell_rule_and_forbidden_chars_cover_edge_cases() {
        assert!(is_shell_rule("shell:ls"));
        assert!(is_shell_rule(" ?shell:ls "));
        assert!(is_shell_rule("!shell:rm"));
        assert!(!is_shell_rule("shell"));
        assert!(!is_shell_rule("edit"));
        assert_eq!(normalize_shell_rule("shell:\x07ls"), None);
        assert_eq!(normalize_shell_rule("shell:ls\u{00a0}-l"), None);
        assert_eq!(normalize_shell_rule("shell:ls\n-l"), None);
        assert_eq!(
            normalize_shell_rule(&format!("shell:{}", "a".repeat(600))),
            None
        );
    }

    #[test]
    fn tokenizer_handles_quotes_escapes_and_rejects_bad_syntax() {
        let rules = vec!["shell:echo".to_owned(), "shell:head".to_owned()];
        assert_eq!(
            evaluate_shell_command("echo \"hello world\"", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("echo \"escaped \\\"quote\\\"\"", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("echo foo\\ bar", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("echo ok|head", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("echo ok&&head", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("   ", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok || head", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok||head", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok & head", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok&head", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo \"$(id)\"", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo \"`id`\"", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo \"unterminated", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo 'unterminated", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok\u{00a0}now", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok |", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("| echo ok", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok 2>/dev/null | head", &rules, None),
            ShellEvalResult::AutoApprove
        );
        assert_eq!(
            evaluate_shell_command("echo 2>&1foo", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo ok\\", &rules, None),
            ShellEvalResult::Prompt
        );
        assert_eq!(
            evaluate_shell_command("echo \"ok\\", &rules, None),
            ShellEvalResult::Prompt
        );
    }

    #[test]
    fn env_assignment_cd_unwrap_and_suggest_edge_cases() {
        assert_eq!(
            parse_shell_pipeline("1VAR=val ls", None).map(|(s, _)| s.len()),
            Some(1)
        );
        assert_eq!(
            parse_shell_pipeline("=val ls", None).map(|(s, _)| s.len()),
            Some(1)
        );
        assert_eq!(parse_shell_pipeline("cd - && ls", Some("/repo")), None);
        assert_eq!(parse_shell_pipeline("cd ~/sub && ls", Some("/repo")), None);
        assert_eq!(
            parse_shell_pipeline("cd /repo/./sub && ls", Some("/repo")).and_then(|(_, d)| d),
            Some("/repo/sub".to_owned())
        );
        assert_eq!(
            parse_shell_pipeline("cd /repo && ls", Some("/repo")).and_then(|(_, d)| d),
            Some("/repo".to_owned())
        );
        assert_eq!(parse_shell_pipeline("cd /repo && ls", Some("")), None);
        assert_eq!(parse_shell_pipeline("cd / && ls", Some("/repo")), None);
        assert_eq!(
            parse_shell_pipeline("cd /repo/a/../.. && ls", Some("/repo")),
            None
        );
        assert_eq!(
            parse_shell_pipeline("cd /repo_other && ls", Some("/repo")),
            None
        );
        assert_eq!(default_prefix_len_for_tokens(&[]), 0);
        let unparseable = suggest_shell_rules("echo ok; ls", None);
        assert!(unparseable.tokens.is_empty());
        assert_eq!(unparseable.default_prefix_len, 0);
        assert!(unparseable.suggested_rules.is_empty());
        let piped = suggest_shell_rules("git status | head", None);
        assert!(piped.suggested_rules.is_empty());
        assert_eq!(piped.tokens, vec!["git", "status"]);
    }

    #[test]
    fn boundary_and_operator_guards_for_shell_policy() {
        assert!(!is_shell_rule("sh"));
        assert!(!is_shell_rule("echo foo"));
        assert_eq!(parse_shell_rule("sh"), None);
        assert_eq!(parse_shell_rule("echo foo"), None);
        assert_eq!(parse_shell_rule(""), None);

        let exact_rule_body = "a".repeat(MAX_SHELL_RULE_BYTES - SHELL_ALLOW_PREFIX.len());
        let exact_rule = format!("{SHELL_ALLOW_PREFIX}{exact_rule_body}");
        assert!(parse_shell_rule(&exact_rule).is_some());

        let over_rule = format!("{exact_rule}a");
        assert_eq!(parse_shell_rule(&over_rule), None);

        let padded_over_rule = format!("shell:ls{}foo", " ".repeat(MAX_SHELL_RULE_BYTES));
        assert_eq!(parse_shell_rule(&padded_over_rule), None);

        let exact_tokens = "shell:t1 t2 t3 t4 t5 t6 t7 t8";
        assert_eq!(
            parse_shell_rule(exact_tokens).map(|r| r.tokens.len()),
            Some(MAX_SHELL_RULE_TOKENS)
        );
        assert_eq!(parse_shell_rule("shell:t1 t2 t3 t4 t5 t6 t7 t8 t9"), None);

        assert_eq!(parse_shell_pipeline("FOO=1 ls", None), None);
        assert_eq!(parse_shell_pipeline("_FOO=1 ls", None), None);
        assert_eq!(parse_shell_pipeline("FOO_1=1 ls", None), None);
        assert_eq!(parse_shell_pipeline("FOO1=1 ls", None), None);
        assert!(parse_shell_pipeline("FOO-1=1 ls", None).is_some());

        assert_eq!(parse_shell_pipeline("", None), None);
        let exact_cmd = "a".repeat(MAX_SHELL_COMMAND_BYTES);
        assert!(parse_shell_pipeline(&exact_cmd, None).is_some());
        let over_cmd = format!("{exact_cmd}a");
        assert_eq!(parse_shell_pipeline(&over_cmd, None), None);

        let piped_cd = parse_shell_pipeline("cd sub | cat", Some("/repo"));
        assert_eq!(
            piped_cd
                .as_ref()
                .map(|(segs, dir)| (segs.len(), dir.is_none())),
            Some((2, true))
        );

        assert!(is_subcommand_like_token("subcmd"));
        assert!(is_subcommand_like_token("sub_cmd"));
        assert!(is_subcommand_like_token("sub-cmd"));
        assert!(!is_subcommand_like_token("sub@cmd"));

        let four_tokens = vec![
            "git".to_owned(),
            "remote".to_owned(),
            "add".to_owned(),
            "origin".to_owned(),
        ];
        assert_eq!(default_prefix_len_for_tokens(&four_tokens), 3);
    }
}
