use super::*;
use std::{collections::BTreeMap, fmt::Write};

/// Each alternative receives a verbatim copy of just its enclosing expression.
/// Only the fallback branch contains nested switches, so nested edits cannot
/// duplicate one another exponentially.
pub fn instrument(source: &str, mutations: &[(usize, &Mutation)]) -> Option<String> {
    let (code, placed) = instrument_partial(source, mutations)?;
    (placed.len() == mutations.len()).then_some(code)
}

/// Return only the IDs whose switches are present in the compiled copy.
/// Sites left out here must always run in a fresh process.
pub fn instrument_partial(
    source: &str,
    mutations: &[(usize, &Mutation)],
) -> Option<(String, HashSet<usize>)> {
    switch_source(source, source, None, mutations, &mut vec![])
        .filter(|(_, placed)| !placed.is_empty())
}

/// The byte ranges refer to the switched Ruby, before baseline-only probes.
pub struct ExpressionProbe {
    pub start: usize,
    pub end: usize,
    pub ids: Vec<usize>,
}

pub fn instrument_with_probes(
    source: &str,
    mutations: &[(usize, &Mutation)],
    fragments: &mut Vec<ExpressionProbe>,
) -> Option<(String, HashSet<usize>)> {
    switch_source(source, source, None, mutations, fragments)
}

pub(super) fn switch_source(
    source: &str,
    compiled: &str,
    regions: Option<&[Region]>,
    mutations: &[(usize, &Mutation)],
    fragments: &mut Vec<ExpressionProbe>,
) -> Option<(String, HashSet<usize>)> {
    let options = Options::default().partial_script(regions.is_some()).build();
    let parsed = ruby_prism::parse_with_options(compiled.as_bytes(), &options);
    if parsed.is_failure() {
        return None;
    }
    let mut sites = Sites {
        regions,
        source,
        ..Sites::default()
    };
    for &(id, m) in mutations {
        if !m.static_site
            && let Some(opener) = &m.heredoc_opener
        {
            sites.fragments.push(ExpressionProbe {
                start: opener.start,
                end: opener.end,
                ids: vec![id],
            });
            continue;
        }
        if m.static_site || m.replacement.contains('\n') || m.replacement == ";" {
            continue;
        }
        if m.start >= m.end || source.get(m.start..m.end).is_none() {
            return None;
        }
        sites.pending.entry(m.start).or_default().push((id, m));
    }
    sites.visit(&parsed.node());
    // ERB probes introduce newlines. Check source order after traversal,
    // since a modifier condition is visited before the heredoc it guards.
    if !sites.erb_heredoc_lines.is_empty() {
        sites.groups.retain(|&(start, _, _)| {
            sites
                .erb_heredoc_lines
                .range(..start)
                .next_back()
                .is_none_or(|(_, &end)| start >= end)
        });
    }
    sites
        .groups
        .sort_by_key(|&(a, b, _)| (a, std::cmp::Reverse(b)));
    if sites.groups.is_empty() && sites.fragments.is_empty() {
        return None;
    }
    let mut placed = HashSet::new();
    let mut output = String::new();
    let mut cursor = 0;
    let mut closing = Vec::new();
    let mut shifts = vec![];
    let mut track = |offset, len| {
        if !sites.fragments.is_empty() {
            shifts.push((offset, len - offset));
        }
    };
    for (start, end, items) in sites.groups {
        while let Some(&finish) = closing.last() {
            if finish > start {
                if finish < end {
                    return None;
                }
                break;
            }
            output.push_str(&source[cursor..finish]);
            output.push_str("))");
            cursor = finish;
            track(cursor, output.len());
            closing.pop();
        }
        output.push_str(&source[cursor..start]);
        cursor = start;
        for (id, m) in items {
            if !placed.insert(id) {
                return None;
            }
            let left = &source[start..m.start];
            let right = &source[m.end..end];
            output.push('(');
            if regions.is_some() {
                output.push('\n');
            }
            write!(
                output,
                "::ENV['RMT_ACTIVE'] == '{id}' ? ({left}{}{right}) : (",
                m.replacement
            )
            .ok()?;
            closing.push(end);
        }
        track(start, output.len());
    }
    while let Some(end) = closing.pop() {
        output.push_str(&source[cursor..end]);
        output.push_str("))");
        cursor = end;
        track(cursor, output.len());
    }
    output.push_str(&source[cursor..]);
    let valid = regions.is_some() || ruby_prism::parse(output.as_bytes()).is_success();
    if !valid {
        return None;
    }
    // A nested switch can move the end of a probe without moving its start.
    let shifted = |pos| {
        pos + shifts[..shifts.partition_point(|&(at, _)| at < pos)]
            .last()
            .map_or(0, |&(_, shift)| shift)
    };
    for mut probe in sites.fragments {
        probe.start = shifted(probe.start);
        probe.end = shifted(probe.end);
        fragments.push(probe);
    }
    Some((output, placed))
}

type Alternatives<'a> = Vec<(usize, &'a Mutation)>;
#[derive(Default)]
struct Sites<'a, 'pr> {
    source: &'a str,
    regions: Option<&'a [Region]>,
    pending: BTreeMap<usize, Alternatives<'a>>,
    groups: Vec<(usize, usize, Alternatives<'a>)>,
    fragments: Vec<ExpressionProbe>,
    erb_heredoc_lines: BTreeMap<usize, usize>,
    stack: Vec<(NodeRange, Node<'pr>)>,
    bindings: std::collections::BTreeSet<usize>,
}
type NodeRange = Option<(usize, usize)>;

// Changing an operator can change how Ruby groups the surrounding expression.
// Keep the edit pending until its switch encloses the affected chain. Stop at
// explicit parentheses and short-circuit boundaries such as the RHS of ||.
fn needs_parent(op: &str, parent: &Node) -> bool {
    if op == "&&" {
        return parent
            .as_and_node()
            .is_some_and(|p| text(&p.operator_loc()) == "&&");
    }
    if !matches!(op, "&" | "**") {
        return false;
    }
    let Some(call) = parent
        .as_call_node()
        .filter(|c| c.call_operator_loc().is_none())
    else {
        return false;
    };
    let Some(message) = call.message_loc() else {
        return false;
    };
    match (op, text(&message)) {
        ("&", "&" | "|" | "^") | ("**", "**" | "*" | "/" | "%") => true,
        ("**", "-") => call.arguments().is_none(),
        _ => false,
    }
}

impl Sites<'_, '_> {
    // A normal switch would duplicate newlines. Probe only a complete
    // keyword value with its own closing delimiter, so no nested switch
    // shares its end offset. Leave the mutation itself for fresh Ruby.
    fn keyword_probe(&self, node: &Node) -> Option<ExpressionProbe> {
        let [.., (_, Node::KeywordHashNode { .. }), (_, pair)] = self.stack.as_slice() else {
            return None;
        };
        let loc = node.location();
        let value = pair.as_assoc_node()?.value().location();
        if value.start() != loc.start()
            || value.end() != loc.end()
            || loc.start_line() == loc.end_line()
        {
            return None;
        }
        let operator = match node {
            Node::HashNode { .. } => "ObjectLiteral",
            Node::CallNode { .. } if node.as_call_node()?.closing_loc()?.end() == loc.end() => {
                "CallExpression"
            }
            _ => return None,
        };
        let (start, end) = (loc.start() as usize, loc.end() as usize);
        // Removing a binding can change how Ruby parses later reads even
        // in tests that never evaluate this value.
        if self.bindings.range(start..end).next().is_some() {
            return None;
        }
        let &(id, _) = self
            .pending
            .get(&start)?
            .iter()
            .find(|(_, edit)| edit.operator == operator && edit.end == end)?;
        Some(ExpressionProbe {
            start,
            end,
            ids: vec![id],
        })
    }
}

impl<'pr> Visit<'pr> for Sites<'_, 'pr> {
    fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
        use Node::*;
        let loc = node.location();
        if rules::binds_local(&node) {
            self.bindings.insert(loc.start() as usize);
        }
        // A switch copies the enclosing expression into its alternative. A
        // second opener would consume the next heredoc even while disabled.
        if heredoc_close(&node).is_some() {
            for (range, _) in &mut self.stack {
                *range = None;
            }
            if let Some(regions) = self.regions
                && let Some((start, _)) =
                    template_span(regions, loc.start() as usize, loc.end() as usize)
            {
                let end = self.source[start..]
                    .find('\n')
                    .map_or(self.source.len(), |i| start + i);
                self.erb_heredoc_lines.insert(start, end);
            }
        }
        let eligible = matches!(
            node,
            CallNode { .. }
                | AndNode { .. }
                | OrNode { .. }
                | IntegerNode { .. }
                | FloatNode { .. }
                | TrueNode { .. }
                | FalseNode { .. }
                | NilNode { .. }
                | LocalVariableReadNode { .. }
                | InstanceVariableReadNode { .. }
                | StringNode { .. }
                | ArrayNode { .. }
                | HashNode { .. }
                | SymbolNode { .. }
                | RangeNode { .. }
                | RegularExpressionNode { .. }
                | InterpolatedStringNode { .. }
                | InterpolatedRegularExpressionNode { .. }
                | IfNode { .. }
                | UnlessNode { .. }
                | LocalVariableOperatorWriteNode { .. }
                | InstanceVariableOperatorWriteNode { .. }
                | CallOperatorWriteNode { .. }
                | IndexOperatorWriteNode { .. }
                | LocalVariableAndWriteNode { .. }
                | LocalVariableOrWriteNode { .. }
                | YieldNode { .. }
                | SuperNode { .. }
                | ForwardingSuperNode { .. }
                | ReturnNode { .. }
                | NextNode { .. }
                | BreakNode { .. }
        ) && !text(&loc).contains('\n')
            && !text(&loc).starts_with("<<")
            && node
                .as_string_node()
                .is_none_or(|s| s.opening_loc().is_some())
            && node
                .as_symbol_node()
                .is_none_or(|s| s.opening_loc().is_some());
        let (start, end) = (loc.start() as usize, loc.end() as usize);
        let span = match self.regions {
            Some(regions) => template_span(regions, start, end),
            None => Some((start, end)),
        };
        // Ruby concatenates adjacent string literals at parse time. A switch
        // can wrap the entire expression or run inside an interpolation, but
        // wrapping a single part would invalidate every probe in this file.
        let part = matches!(self.stack.last(), Some((_, InterpolatedStringNode { .. })));
        self.stack
            .push((if eligible && !part { span } else { None }, node));
    }
    fn visit_branch_node_leave(&mut self) {
        let (range, node) = self.stack.pop().unwrap();
        let Some((start, end)) = range else {
            if self.regions.is_some() {
                return;
            }
            if let Some(probe) = self.keyword_probe(&node) {
                self.fragments.push(probe);
            } else if let Some(string) = node.as_interpolated_string_node()
                && string.opening_loc().is_none()
                && text(&node.location()).contains('\n')
                && string
                    .parts()
                    .iter()
                    .all(|p| matches!(p.location().as_slice().first(), Some(b'"' | b'\'')))
            {
                // Only direct literal parts share this expression's evaluation.
                let mut ids = vec![];
                for part in string.parts().iter() {
                    let loc = part.location();
                    if let Some(items) = self.pending.get(&(loc.start() as usize)) {
                        ids.extend(items.iter().filter_map(|&(i, edit)| {
                            (edit.operator == "StringLiteral" && edit.end == loc.end() as usize)
                                .then_some(i)
                        }));
                    }
                }
                if !ids.is_empty() {
                    self.fragments.push(ExpressionProbe {
                        start: node.location().start() as usize,
                        end: node.location().end() as usize,
                        ids,
                    });
                }
            }
            return;
        };
        let mut edits = vec![];
        let positions: Vec<_> = self.pending.range(start..end).map(|(&i, _)| i).collect();
        for i in positions {
            let items = self.pending.get_mut(&i).unwrap();
            items.retain(|&(id, m)| {
                if m.end <= end
                    && !self.stack.last().is_some_and(|(_, parent)| {
                        needs_parent(&self.source[m.start..m.end], parent)
                    })
                {
                    edits.push((id, m));
                    false
                } else {
                    true
                }
            });
            if items.is_empty() {
                self.pending.remove(&i);
            }
        }
        if !edits.is_empty() {
            self.groups.push((start, end, edits));
        }
    }
    fn visit_leaf_node_enter(&mut self, n: Node<'pr>) {
        self.visit_branch_node_enter(n);
        self.visit_branch_node_leave()
    }
}
