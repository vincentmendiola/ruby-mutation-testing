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
pub struct StringProbe {
    pub start: usize,
    pub end: usize,
    pub ids: Vec<usize>,
}

pub fn instrument_with_strings(
    source: &str,
    mutations: &[(usize, &Mutation)],
    fragments: &mut Vec<StringProbe>,
) -> Option<(String, HashSet<usize>)> {
    switch_source(source, source, None, mutations, fragments)
}

pub(super) fn switch_source(
    source: &str,
    compiled: &str,
    regions: Option<&[Region]>,
    mutations: &[(usize, &Mutation)],
    fragments: &mut Vec<StringProbe>,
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
        if m.static_site || m.replacement.contains('\n') || m.replacement == ";" {
            continue;
        }
        if m.start >= m.end || source.get(m.start..m.end).is_none() {
            return None;
        }
        sites.pending.entry(m.start).or_default().push((id, m));
    }
    sites.visit(&parsed.node());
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
    // Nested switches can move the closing quote without moving the opener.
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
    fragments: Vec<StringProbe>,
    stack: Vec<(NodeRange, Node<'pr>)>,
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
    fn heredoc_body(&self, node: &Node) -> Option<(usize, usize)> {
        use Node::*;
        if self.regions.is_some() || !node.location().as_slice().starts_with(b"<<") {
            return None;
        }
        // Only direct method statements, optionally assigned or used as a
        // receiver. Arguments, concatenation and conditional contexts stay fresh.
        let mut parents = self.stack.iter().rev().map(|(_, parent)| parent).peekable();
        while let Some(call) = parents.peek().and_then(|p| p.as_call_node()) {
            if call.arguments().is_some()
                || call.block().is_some()
                || call.receiver()?.location().start() != node.location().start()
            {
                return None;
            }
            parents.next();
        }
        parents.next_if(|p| matches!(p, LocalVariableWriteNode { .. }));
        if !matches!(parents.next(), Some(StatementsNode { .. }))
            || !matches!(parents.next(), Some(DefNode { .. }))
        {
            return None;
        }
        // Prism also represents dedented literal lines as separate parts.
        let (first, close) = if let Some(s) = node.as_string_node() {
            (s.content_loc().start(), s.closing_loc()?)
        } else {
            let s = node.as_interpolated_string_node()?;
            if !s.parts().iter().all(|p| p.as_string_node().is_some()) {
                return None;
            }
            (
                s.parts().iter().next()?.location().start(),
                s.closing_loc()?,
            )
        };
        let first = first as usize;
        // Multiple openers can even occur in separate statements on one line.
        let tail = &self.source[node.location().end() as usize..first];
        if tail.matches('\n').count() != 1 || tail.contains("<<") {
            return None;
        }
        let end = close.start() as usize;
        // Removing body lines can also change later line-number literals.
        (!self.source[end..].contains("__LINE__")).then_some((first, end))
    }
}

impl<'pr> Visit<'pr> for Sites<'_, 'pr> {
    fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
        use Node::*;
        let loc = node.location();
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
            let mut ids = vec![];
            let mut collect = |start, end| {
                if let Some(items) = self.pending.get(&start) {
                    ids.extend(items.iter().filter_map(|&(i, edit)| {
                        (edit.operator == "StringLiteral" && edit.end == end).then_some(i)
                    }));
                }
            };
            if let Some((start, end)) = self.heredoc_body(&node) {
                collect(start, end);
            } else if self.regions.is_none()
                && let Some(string) = node.as_interpolated_string_node()
                && string.opening_loc().is_none()
                && text(&node.location()).contains('\n')
                && string
                    .parts()
                    .iter()
                    .all(|p| matches!(p.location().as_slice().first(), Some(b'"' | b'\'')))
            {
                // Only direct literal parts share this expression's evaluation.
                for part in string.parts().iter() {
                    let loc = part.location();
                    collect(loc.start() as usize, loc.end() as usize);
                }
            }
            if !ids.is_empty() {
                self.fragments.push(StringProbe {
                    start: node.location().start() as usize,
                    end: node.location().end() as usize,
                    ids,
                });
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
