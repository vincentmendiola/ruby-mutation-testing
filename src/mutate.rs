//! Prism spans use byte offsets. Only edit original Ruby, never generated ERB glue.
use anyhow::{Context, Result, ensure};
use ruby_prism::{Location, Node, Options, Version, Visit};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::Write,
    process::{Command, Stdio},
};

mod instrument;
mod rails;
mod rules;
pub use instrument::{ExpressionProbe, instrument, instrument_partial, instrument_with_probes};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mutation {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
    pub operator: String,
    pub ignored: Option<String>,
    pub static_site: bool,
    #[serde(skip)]
    pub array_entry: Option<usize>,
    #[serde(skip)]
    pub default_definition_line: Option<usize>,
    #[serde(skip)]
    pub inline_branch: bool,
    #[serde(skip)]
    pub probe_span: Option<std::ops::Range<usize>>,
}

// (compiled start, template start, length), in bytes
type Region = (usize, usize, usize);

fn erb_command(root: &std::path::Path) -> Command {
    let mut ruby = Command::new("ruby");
    ruby.current_dir(root);
    if root.join("Gemfile").is_file() {
        ruby.arg("-rbundler/setup");
    }
    ruby
}

fn compile_erb(source: &str) -> Result<(String, Vec<Region>)> {
    let mut ruby = erb_command(std::path::Path::new("."))
        .args(["-e", include_str!("mutate/erb.rb")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting Action View ERB compiler")?;
    let sent = ruby.stdin.take().unwrap().write_all(source.as_bytes());
    let out = ruby.wait_with_output()?;
    ensure!(
        out.status.success(),
        "Action View ERB compilation failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    sent?;
    let (compiled, regions): (String, Vec<Region>) = serde_json::from_slice(&out.stdout)?;
    for &(a, b, n) in &regions {
        ensure!(
            source.get(b..b + n).is_some() && compiled.get(a..a + n) == source.get(b..b + n),
            "unresolved ERB mapping at byte {b}"
        );
    }
    Ok((compiled, regions))
}

pub fn validate_erb(source: &str) -> Result<()> {
    compile_erb(source).map(|_| ())
}

/// Convert a span only if the complete expression belongs to a single tag.
fn template_span(regions: &[Region], start: usize, end: usize) -> Option<(usize, usize)> {
    let i = regions.partition_point(|&(a, _, _)| a <= start);
    let &(a, b, n) = regions[..i].last()?;
    (end <= a + n).then(|| (b + (start - a), b + (end - a)))
}

type TemplateProbe = (String, Vec<(usize, usize, usize)>);

/// Produce a baseline-only ERB template and compiled Ruby branch coordinates.
/// Action View prefixes the first line with the virtual path and local bindings.
/// A newline *inside* the switch isolates its column from that runtime prefix.
pub fn instrument_erb(source: &str, edits: &[(usize, &Mutation)]) -> Result<Option<TemplateProbe>> {
    if edits.is_empty() || source.contains("RMT_ACTIVE") {
        return Ok(None);
    }
    let (compiled, regions) = compile_erb(source)?;
    ensure!(
        !compiled.contains("__LINE__"),
        "cannot add ERB coverage probes without changing __LINE__"
    );
    let Some((template, mut pending)) =
        instrument::switch_source(source, &compiled, Some(&regions), edits, &mut vec![])
    else {
        return Ok(None);
    };
    let (verified, _) = compile_erb(&template)?;
    let mut markers = Vec::new();
    for (line, code) in verified.lines().enumerate() {
        let Some(value) = code.strip_prefix("::ENV['RMT_ACTIVE'] == '") else {
            continue;
        };
        let (id, _) = value.split_once("' ? ").context("unresolved ERB probe")?;
        let index = id.parse()?;
        ensure!(pending.remove(&index), "ambiguous ERB probe {index}");
        markers.push((index, line + 1, 0));
    }
    ensure!(
        pending.is_empty(),
        "some ERB probes could not be mapped to compiled Ruby"
    );
    Ok(Some((template, markers)))
}

pub fn generate(path: &str, source: &str, rails: bool) -> Result<Vec<Mutation>> {
    generate_with_options(path, source, rails, Version::CRuby4_0)
}

pub fn generate_with_options(
    path: &str,
    source: &str,
    rails: bool,
    version: Version,
) -> Result<Vec<Mutation>> {
    generate_filtered(path, source, rails, version, |_| Ok(()))
}

/// Apply project filters before choosing between equivalent edits.
pub fn generate_filtered(
    path: &str,
    source: &str,
    rails: bool,
    version: Version,
    select: impl FnOnce(&mut Vec<Mutation>) -> Result<()>,
) -> Result<Vec<Mutation>> {
    let erb = path.ends_with(".erb");
    let compiled = erb
        .then(|| compile_erb(source))
        .transpose()
        .with_context(|| path.to_owned())?;
    let code = compiled.as_ref().map_or(source, |c| c.0.as_str());
    let opts = Options::default()
        .version(version)
        .partial_script(erb)
        .build();
    let result = ruby_prism::parse_with_options(code.as_bytes(), &opts);
    if let Some(err) = result.errors().next() {
        anyhow::bail!(
            "{path}:{}: {}",
            err.location().start_line(),
            String::from_utf8_lossy(err.message())
        );
    }
    let mut catalog = Catalog {
        code,
        path,
        rails,
        context: rails::Context::default(),
        parents: vec![],
        edits: vec![],
        leading_calls: vec![],
        guards: vec![],
        bindings: Default::default(),
        keyword_values: HashSet::new(),
    };
    catalog.visit(&result.node());
    let mut edits = catalog.edits;
    if code.contains("<<") {
        let mut heredocs = Heredocs::default();
        heredocs.visit(&result.node());
        if !heredocs.pairs.is_empty() {
            edits.retain_mut(|m| m.probe_span.is_some() || heredocs.adjust(code, m));
        }
    }
    // Preserve later source locations even in tests that skip the value.
    // After heredoc adjustment only exact Prism spans remain eligible.
    if !erb && !catalog.keyword_values.is_empty() {
        for m in &mut edits {
            if matches!(m.operator.as_str(), "ObjectLiteral" | "CallExpression")
                && catalog.keyword_values.contains(&(m.start, m.end))
            {
                let mut replacement = format!("({}", m.replacement);
                append_line_endings(&mut replacement, &source[m.start..m.end]);
                replacement.push(')');
                m.replacement = replacement;
                // Removing a binding can change later reads even if the
                // expression never executes. Keep the full selection then.
                if catalog.bindings.range(m.start..m.end).next().is_none() {
                    m.probe_span = Some(m.start..m.end);
                }
            }
        }
    }
    if let Some((_, regions)) = &compiled {
        edits.retain_mut(|m| {
            let Some((start, end)) = template_span(regions, m.start, m.end) else {
                return false;
            };
            m.start = start;
            m.end = end;
            m.static_site = false;
            true
        });
    }
    // Give the specific Rails rule control if removing the enclosing body
    // produces exactly the same edit as removing a single Rails declaration.
    edits.sort_by_key(|m| (m.start, m.end, !m.operator.starts_with("Rails")));
    let mut seen = HashSet::new();
    edits.retain(|m| seen.insert(output_key(source.as_bytes(), m)));
    for comment in result.comments() {
        let loc = comment.location();
        let Some(rest) = text(&loc).strip_prefix('#').map(str::trim_start) else {
            continue;
        };
        let Some(rest) = rest
            .strip_prefix("Stryker ")
            .or_else(|| rest.strip_prefix("RMT "))
        else {
            continue;
        };
        let (spec, reason) = rest
            .split_once(':')
            .unwrap_or((rest, "disabled by directive"));
        let Some((action, spec)) = spec.split_once(' ') else {
            continue;
        };
        if !matches!(action, "disable" | "restore" | "enable") {
            continue;
        }
        let (next, names) = spec
            .strip_prefix("next-line ")
            .map_or((false, spec), |s| (true, s));
        let offset = loc.start() as usize;
        let offset = if let Some((_, regions)) = &compiled {
            let Some(&(a, b, _)) = regions
                .iter()
                .find(|&&(a, _, n)| offset >= a && offset < a + n)
            else {
                continue;
            };
            b + (offset - a)
        } else {
            offset
        };
        let Some(line) = source[offset..].find('\n').map(|i| offset + i + 1) else {
            continue;
        };
        let end = if next {
            source[line..].find('\n').map_or(source.len(), |n| line + n)
        } else {
            source.len()
        };
        for m in edits
            .iter_mut()
            .filter(|m| m.start >= line && m.start < end)
        {
            if names
                .split(',')
                .any(|name| matches!(name.trim(), "all" | "*") || name.trim() == m.operator)
            {
                m.ignored = (action == "disable").then(|| reason.trim().to_string());
            }
        }
    }
    select(&mut edits)?;
    if !catalog.leading_calls.is_empty() || !catalog.guards.is_empty() {
        let mut active: HashSet<_> = edits
            .iter()
            .filter(|m| {
                m.ignored.is_none()
                    && (m.replacement == "nil"
                        || (m.operator == "ConditionalExpression" && m.replacement == "false"))
            })
            .map(|m| (m.start, m.end, m.replacement.as_str()))
            .collect();
        let source_span = |start, end| match &compiled {
            Some((_, regions)) => template_span(regions, start, end),
            None => Some((start, end)),
        };
        let redundant: HashSet<_> = catalog
            .leading_calls
            .into_iter()
            .filter_map(|(start, end, len, replacement)| {
                let skipped = start + len..end;
                if catalog.bindings.range(skipped.clone()).next().is_some()
                    || code[skipped].contains('\n')
                {
                    return None;
                }
                let span = source_span(start, end)?;
                if !active.contains(&(span.0, span.1, replacement)) {
                    return None;
                }
                // Prism visits outer calls first. Carry equivalence through
                // filtered intermediate links in a safe-navigation chain.
                active.insert((span.0, span.0 + len, "nil"));
                Some((span.0, span.0 + len))
            })
            .collect();
        let guards: HashSet<_> = catalog
            .guards
            .into_iter()
            .filter_map(|(start, end, predicate, off)| {
                let (a, b) = source_span(start, end)?;
                active.contains(&(a, b, "nil")).then_some((
                    a + (predicate.start - start),
                    a + (predicate.end - start),
                    off,
                ))
            })
            .collect();
        edits.retain(|m| {
            m.ignored.is_some()
                || match m.operator.as_str() {
                    "CallExpression" if m.replacement == "nil" => {
                        !redundant.contains(&(m.start, m.end))
                    }
                    "ConditionalExpression" => {
                        !guards.contains(&(m.start, m.end, m.replacement.as_str()))
                    }
                    _ => true,
                }
        });
    }
    Ok(edits)
}

// Prism locates a heredoc expression on its opening line. Its body may be
// outside every enclosing expression, even the method's statements node.
#[derive(Default)]
struct Heredocs {
    // Opener -> end of terminator, terminator -> opener.
    pairs: std::collections::BTreeMap<usize, usize>,
}

fn heredoc_close<'pr>(node: &Node<'pr>) -> Option<Location<'pr>> {
    if !node.location().as_slice().starts_with(b"<<") {
        return None;
    }
    match node {
        Node::StringNode { .. } => node.as_string_node()?.closing_loc(),
        Node::InterpolatedStringNode { .. } => node.as_interpolated_string_node()?.closing_loc(),
        Node::XStringNode { .. } => Some(node.as_x_string_node()?.closing_loc()),
        Node::InterpolatedXStringNode { .. } => {
            Some(node.as_interpolated_x_string_node()?.closing_loc())
        }
        _ => None,
    }
}

impl<'pr> Visit<'pr> for Heredocs {
    fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
        self.visit_leaf_node_enter(node);
    }

    fn visit_leaf_node_enter(&mut self, node: Node<'pr>) {
        if let Some(close) = heredoc_close(&node) {
            let start = node.location().start() as usize;
            let last = close.start() as usize;
            // Preserve the line ending that separates the next statement.
            self.pairs.insert(
                start,
                last + text(&close).trim_end_matches(['\r', '\n']).len(),
            );
            self.pairs.insert(last, start);
        }
    }
}

impl Heredocs {
    fn adjust(&self, code: &str, edit: &mut Mutation) -> bool {
        let original = &code[edit.start..edit.end];
        // A wrapper retains the whole expression. Removing a method call
        // can likewise retain a receiver that contains the opener.
        if edit.replacement.contains(original) {
            return true;
        }
        let start = if original.starts_with(&edit.replacement) {
            edit.start + edit.replacement.len()
        } else {
            edit.start
        };
        let end = self
            .pairs
            .range(start..edit.end)
            .map(|(_, &mate)| mate)
            .max()
            .unwrap_or(0);
        if end > edit.end {
            // Never extend across a sibling argument, closing delimiter or comment.
            if !code[edit.end..]
                .split('\n')
                .next()
                .unwrap()
                .trim()
                .is_empty()
            {
                return false;
            }
            edit.end = end;
        }
        // A neighboring or retained opener still owns this terminator.
        !self
            .pairs
            .range(start..edit.end)
            .any(|(_, &mate)| mate < start)
    }
}

// Trim the common suffix, then the common prefix, of source and edited source.
// Compare across the edit boundary so removing either ! in !!x gives one key.
// Keep the actual Prism span intact for instrumentation, reports and IDs.
fn output_key(source: &[u8], edit: &Mutation) -> (usize, usize, Vec<u8>) {
    let prefix = &source[..edit.start];
    let replacement = edit.replacement.as_bytes();
    let suffix = source[..edit.end]
        .iter()
        .rev()
        .zip(replacement.iter().rev().chain(prefix.iter().rev()))
        .take_while(|(a, b)| a == b)
        .count();
    let end = edit.end - suffix;
    let new_end = edit.start + replacement.len() - suffix;
    let start = edit.start.min(end).min(new_end);
    let changed = prefix[start..]
        .iter()
        .chain(replacement)
        .take(new_end - start);
    let common = source[start..end]
        .iter()
        .zip(changed.clone())
        .take_while(|(a, b)| a == b)
        .count();
    (start + common, end, changed.skip(common).copied().collect())
}

fn text<'a>(loc: &Location<'a>) -> &'a str {
    std::str::from_utf8(loc.as_slice()).expect("Prism offset inside UTF-8 source")
}

fn append_line_endings(replacement: &mut String, original: &str) {
    for line in original.split_inclusive('\n').filter(|s| s.ends_with('\n')) {
        replacement.push_str(if line.ends_with("\r\n") { "\r\n" } else { "\n" });
    }
}

fn dependency(node: &ruby_prism::CallNode) -> bool {
    node.receiver().is_none()
        && node.message_loc().is_some_and(|m| {
            matches!(
                text(&m),
                "require" | "require_relative" | "load" | "autoload"
            )
        })
}

struct Catalog<'a, 'pr> {
    code: &'a str,
    path: &'a str,
    rails: bool,
    context: rails::Context<'pr>,
    parents: Vec<Node<'pr>>,
    edits: Vec<Mutation>,
    // Outer span, leading call length in compiled Ruby bytes and equivalent replacement.
    leading_calls: Vec<(usize, usize, usize, &'static str)>,
    // Body span, predicate span and value that skips the only statement.
    guards: Vec<(usize, usize, std::ops::Range<usize>, &'static str)>,
    bindings: std::collections::BTreeSet<usize>,
    keyword_values: HashSet<(usize, usize)>,
}

impl<'pr> Visit<'pr> for Catalog<'_, 'pr> {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        // Module paths are dependency declarations, not string data.
        if dependency(node) {
            // The skipped arguments may still bind locals or implicit parameters.
            if !self.leading_calls.is_empty() || !self.keyword_values.is_empty() {
                self.bindings.insert(node.location().start() as usize);
            }
            return;
        }
        ruby_prism::visit_call_node(self, node);
    }
    // Prism dispatches typed children directly, bypassing branch-enter hooks.
    fn visit_rescue_node(&mut self, node: &ruby_prism::RescueNode<'pr>) {
        if let Some(body) = node.statements() {
            self.edit(body.location(), "raise", "Rescue");
        }
        ruby_prism::visit_rescue_node(self, node);
    }
    fn visit_ensure_node(&mut self, node: &ruby_prism::EnsureNode<'pr>) {
        if let Some(body) = node.statements() {
            self.edit(body.location(), "nil", "Ensure");
        }
        ruby_prism::visit_ensure_node(self, node);
    }
    fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
        if self.rails {
            self.context.enter(&node, self.path);
        }
        self.rules(&node);
        self.parents.push(node);
    }
    fn visit_branch_node_leave(&mut self) {
        if let Some(node) = self.parents.pop()
            && self.rails
            && matches!(node, Node::ClassNode { .. } | Node::ModuleNode { .. })
        {
            self.context.leave();
        }
    }
    fn visit_leaf_node_enter(&mut self, node: Node<'pr>) {
        self.rules(&node);
    }
}

impl Catalog<'_, '_> {
    fn edit(&mut self, loc: Location, replacement: &str, operator: &str) {
        self.replace(
            loc.start() as usize,
            loc.end() as usize,
            replacement,
            operator,
        );
    }
    fn replace(&mut self, start: usize, end: usize, replacement: &str, operator: &str) {
        if start >= end || self.code.get(start..end).is_none_or(|s| s == replacement) {
            return;
        }
        let static_site = !self
            .parents
            .iter()
            .any(|p| matches!(p, Node::DefNode { .. } | Node::LambdaNode { .. }));
        // Only use the entry of an array that is itself a statement. In a
        // nested array the line hit can belong solely to a deferred lambda.
        let array_entry = self
            .parents
            .rsplit(|n| {
                matches!(
                    n,
                    Node::StatementsNode { .. }
                        | Node::LambdaNode { .. }
                        | Node::BlockNode { .. }
                        | Node::DefNode { .. }
                )
            })
            .next()
            .and_then(|nodes| nodes.first())
            .and_then(|n| n.as_array_node())
            .and_then(|a| a.elements().iter().next())
            .and_then(|n| n.as_call_node().filter(|call| call.block().is_none()))
            .map(|first| first.location())
            .filter(|loc| loc.start_line() == loc.end_line())
            .map(|loc| loc.start_line() as usize);
        let default_definition_line = self.parents.iter().rev().find_map(|node| {
            let loc = if let Some(def) = node.as_def_node() {
                def.parameters()?.location()
            } else {
                node.as_lambda_node()?.parameters()?.location()
            };
            (loc.start() as usize <= start && end <= loc.end() as usize)
                .then(|| node.location().start_line() as usize)
        });
        self.edits.push(Mutation {
            start,
            end,
            replacement: replacement.into(),
            operator: operator.into(),
            ignored: None,
            static_site,
            probe_span: None,
            array_entry,
            default_definition_line,
            inline_branch: self.parents.iter().rev().any(|node| {
                let loc = node.location();
                matches!(
                    node,
                    Node::IfNode { .. }
                        | Node::UnlessNode { .. }
                        | Node::AndNode { .. }
                        | Node::OrNode { .. }
                ) && loc.start_line() == loc.end_line()
            }),
        });
    }
}
#[cfg(test)]
mod tests;
