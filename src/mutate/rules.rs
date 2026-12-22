use super::*;
use ruby_prism::CallNode;

fn arithmetic(op: &str) -> Option<&'static str> {
    Some(match op {
        "+" => "-",
        "-" => "+",
        "*" => "/",
        "/" => "*",
        "%" => "*",
        "**" => "*",
        "&" => "|",
        "|" => "&",
        "^" => "&",
        "<<" => ">>",
        ">>" => "<<",
        "&&" => "||",
        "||" => "&&",
        "and" => "or",
        "or" => "and",
        _ => return None,
    })
}

// Even unreachable syntax can declare a local or set a lambda's arity.
fn binds_local(n: &Node) -> bool {
    use Node::*;
    matches!(
        n,
        LocalVariableWriteNode { .. }
            | LocalVariableAndWriteNode { .. }
            | LocalVariableOrWriteNode { .. }
            | LocalVariableOperatorWriteNode { .. }
            | LocalVariableTargetNode { .. }
            | MatchWriteNode { .. }
            | MultiWriteNode { .. }
            | ItLocalVariableReadNode { .. }
    ) || matches!(n, LocalVariableReadNode { .. })
        && matches!(n.location().as_slice(), [b'_', b'1'..=b'9'])
}

impl Catalog<'_, '_> {
    pub(super) fn rules(&mut self, n: &Node) {
        use Node::*;
        let loc = n.location();
        if (!self.leading_calls.is_empty() || !self.keyword_values.is_empty()) && binds_local(n) {
            self.bindings.insert(loc.start() as usize);
        }
        if matches!(n, StringNode { .. } | InterpolatedStringNode { .. })
            && self.clear_heredoc(n).is_some()
        {
            return;
        }
        let parent = self.parents.last();
        match n {
            TrueNode { .. } => self.edit(loc, "false", "BooleanLiteral"),
            FalseNode { .. } => self.edit(loc, "true", "BooleanLiteral"),
            IntegerNode { .. } | FloatNode { .. } => {
                if let Some(sign) = text(&loc)
                    .as_bytes()
                    .first()
                    .filter(|c| matches!(c, b'+' | b'-'))
                {
                    self.replace(
                        loc.start() as usize,
                        loc.start() as usize + 1,
                        if *sign == b'-' { "+" } else { "-" },
                        "UnaryOperator",
                    )
                }
                let replacement = match n.as_float_node() {
                    Some(float) if float.value() == 0.0 => "1.0",
                    Some(_) => "0.0",
                    None if n.as_integer_node().unwrap().value().to_u32_digits().1 == [0] => "1",
                    None => "0",
                };
                self.edit(loc, replacement, "NumericLiteral")
            }
            ArrayNode { .. } => {
                let a = n.as_array_node().unwrap();
                if a.opening_loc().is_some() {
                    self.edit(
                        loc,
                        if a.elements().is_empty() {
                            "[nil]"
                        } else {
                            "[]"
                        },
                        "ArrayDeclaration",
                    )
                }
            }
            AssocNode { .. } if matches!(parent, Some(KeywordHashNode { .. })) => {
                let value = n.as_assoc_node().unwrap().value();
                let span = value.location();
                // Require a closing delimiter of the value's own, so a
                // nested switch cannot share the probe's closing offset.
                if span.start_line() != span.end_line()
                    && (value.as_hash_node().is_some()
                        || value
                            .as_call_node()
                            .and_then(|c| c.closing_loc())
                            .is_some_and(|close| close.end() == span.end()))
                {
                    self.keyword_values
                        .insert((span.start() as usize, span.end() as usize));
                }
            }
            HashNode { .. } => {
                let empty = n.as_hash_node().unwrap().elements().is_empty();
                self.edit(
                    loc,
                    if empty { "{nil => nil}" } else { "{}" },
                    "ObjectLiteral",
                )
            }
            SymbolNode { .. }
                if text(&loc).starts_with(':')
                    && !matches!(parent, Some(AliasMethodNode { .. } | UndefNode { .. })) =>
            {
                self.edit(loc, ":__rmt_mutated__", "SymbolLiteral")
            }
            StringNode { .. } => {
                if parent.is_some_and(|p| {
                    p.as_assoc_node()
                        .is_some_and(|pair| pair.key().location().start() == loc.start())
                }) {
                    return;
                }
                let s = n.as_string_node().unwrap();
                if let Some(open) = s.opening_loc() {
                    let content = s.content_loc();
                    if text(&open).starts_with("<<") {
                        self.edit(content, "", "StringLiteral")
                    } else if s.closing_loc().is_some() {
                        self.edit(
                            loc,
                            if content.as_slice().is_empty() {
                                "\"rmt\""
                            } else {
                                "\"\""
                            },
                            "StringLiteral",
                        )
                    }
                } else if let Some(rx) =
                    parent.and_then(|n| n.as_interpolated_regular_expression_node())
                {
                    let part = s.content_loc();
                    // Do not interpret a fragment split inside a class or escape.
                    if !text(&rx.location()).contains('[') && !text(&part).ends_with('\\') {
                        self.regex(part, rx.is_extended(), None);
                    }
                }
            }
            InterpolatedStringNode { .. } => {
                let s = n.as_interpolated_string_node().unwrap();
                if s.opening_loc().is_some_and(|l| text(&l).starts_with("<<")) {
                    if let (Some(first), Some(close)) = (s.parts().iter().next(), s.closing_loc()) {
                        self.replace(
                            first.location().start() as usize,
                            close.start() as usize,
                            "",
                            "StringLiteral",
                        )
                    }
                } else {
                    self.edit(loc, "\"\"", "StringLiteral")
                }
            }
            RegularExpressionNode { .. } => {
                let rx = n.as_regular_expression_node().unwrap();
                self.regex(rx.content_loc(), rx.is_extended(), Some(rx.closing_loc()));
            }
            RangeNode { .. } => {
                let range = n.as_range_node().unwrap();
                if range.right().is_some() {
                    self.edit(
                        range.operator_loc(),
                        if range.is_exclude_end() { ".." } else { "..." },
                        "Range",
                    )
                }
            }
            AndNode { .. } | OrNode { .. } => {
                self.boolean_result(n);
                let op = if let Some(a) = n.as_and_node() {
                    a.operator_loc()
                } else {
                    n.as_or_node().unwrap().operator_loc()
                };
                if let Some(new) = arithmetic(text(&op)) {
                    self.edit(op, new, "LogicalOperator")
                }
            }
            IfNode { .. } => self.condition(n.as_if_node().unwrap().predicate()),
            UnlessNode { .. } => self.condition(n.as_unless_node().unwrap().predicate()),
            WhileNode { .. } => self.false_condition(n.as_while_node().unwrap().predicate()),
            UntilNode { .. } => self.edit(
                n.as_until_node().unwrap().predicate().location(),
                "true",
                "ConditionalExpression",
            ),
            ForNode { .. } => self.edit(
                n.as_for_node().unwrap().collection().location(),
                "[]",
                "ConditionalExpression",
            ),
            WhenNode { .. } => {
                if let Some(body) = n.as_when_node().unwrap().statements() {
                    self.edit(body.location(), "nil", "ConditionalExpression")
                }
            }
            InNode { .. } => {
                if let Some(body) = n.as_in_node().unwrap().statements() {
                    self.edit(body.location(), "nil", "ConditionalExpression")
                }
            }
            RescueModifierNode { .. } => self.edit(
                loc,
                text(&n.as_rescue_modifier_node().unwrap().expression().location()),
                "Rescue",
            ),
            CallNode { .. } => self.call(n.as_call_node().unwrap()),
            OptionalParameterNode { .. } | OptionalKeywordParameterNode { .. } => {
                let (value, operator) = if let Some(arg) = n.as_optional_parameter_node() {
                    (arg.value(), "DefaultArgument")
                } else {
                    (
                        n.as_optional_keyword_parameter_node().unwrap().value(),
                        "KeywordDefault",
                    )
                };
                if value.as_false_node().is_none() || !condition_only(n, parent) {
                    self.edit(value.location(), "nil", operator)
                }
            }
            StatementsNode { .. } => {
                let operator = match parent {
                    Some(DefNode { .. }) => "MethodBody",
                    Some(BlockNode { .. }) => "BlockStatement",
                    Some(LambdaNode { .. }) => "ArrowFunction",
                    _ => return,
                };
                self.edit(loc, "nil", operator);
                let statements = n.as_statements_node().unwrap();
                let mut body = statements.body().iter();
                if let Some(only) = body.next()
                    && body.next().is_none()
                {
                    if only.as_and_node().is_some() {
                        self.leading_and(only, "nil");
                    } else if matches!(only, IfNode { .. } | UnlessNode { .. }) {
                        self.guarded_body(only);
                    }
                }
            }
            YieldNode { .. } | ForwardingSuperNode { .. } | SuperNode { .. } => {
                self.edit(loc, "nil", "Delegation")
            }
            ReturnNode { .. } | BreakNode { .. } | NextNode { .. } => {
                self.edit(loc, "nil", "ControlFlow")
            }
            _ => self.assignment(n),
        }
    }
    fn boolean_result(&mut self, n: &Node) {
        // For a nested boolean operand keep only the value that lets the
        // other operand decide the outcome. Never force a loop to continue.
        let values: &[&str] = match self.parents.last() {
            Some(Node::AndNode { .. }) => &["true"],
            Some(Node::OrNode { .. }) => &["false"],
            Some(Node::WhileNode { .. } | Node::UntilNode { .. }) => &[],
            _ => &["true", "false"],
        };
        for value in values {
            self.edit(n.location(), value, "ConditionalExpression")
        }
    }
    fn condition(&mut self, p: Node) {
        if !matches!(p, Node::TrueNode { .. } | Node::FalseNode { .. }) {
            self.edit(p.location(), "true", "ConditionalExpression");
            self.false_condition(p);
        }
    }

    fn false_condition(&mut self, predicate: Node) {
        self.edit(predicate.location(), "false", "ConditionalExpression");
        // Only a direct truth test discards the difference between nil and false.
        if predicate.as_and_node().is_some() {
            self.leading_and(predicate, "false");
        }
    }

    fn guarded_body(&mut self, guard: Node) {
        let loc = guard.location();
        if loc.start_line() != loc.end_line()
            || self
                .parents
                .iter()
                .any(|p| matches!(p, Node::DefinedNode { .. }))
        {
            return;
        }
        let (predicate, body, off) = if let Some(branch) = guard.as_if_node()
            && branch.subsequent().is_none()
        {
            (branch.predicate(), branch.statements(), "false")
        } else if let Some(branch) = guard.as_unless_node()
            && branch.else_clause().is_none()
        {
            (branch.predicate(), branch.statements(), "true")
        } else {
            return;
        };

        // Even dead code can introduce locals or change a block's implicit arity.
        fn read(n: Node) -> bool {
            matches!(
                n,
                Node::SelfNode { .. } | Node::InstanceVariableReadNode { .. }
            ) || (n.as_local_variable_read_node().is_some()
                && !matches!(n.location().as_slice(), [b'_', b'1'..=b'9']))
        }
        fn simple(n: Node) -> bool {
            if let Some(call) = n.as_call_node() {
                call.arguments().is_none()
                    && call.block().is_none()
                    && call.receiver().is_none_or(read)
            } else {
                read(n)
            }
        }
        if let Some(body) = body
            && body.body().len() == 1
            && body.body().iter().all(simple)
        {
            let p = predicate.location();
            if simple(predicate) {
                self.guards.push((
                    loc.start() as usize,
                    loc.end() as usize,
                    p.start() as usize..p.end() as usize,
                    off,
                ));
            }
        }
    }

    fn leading_and(&mut self, mut left: Node, replacement: &'static str) {
        let loc = left.location();
        while let Some(and) = left.as_and_node() {
            if text(&and.operator_loc()) != "&&" {
                return;
            }
            left = and.left();
        }
        if left.as_call_node().is_some() {
            self.leading_calls.push((
                loc.start() as usize,
                loc.end() as usize,
                left.location().as_slice().len(),
                replacement,
            ));
        }
    }

    fn clear_heredoc(&mut self, node: &Node) -> Option<()> {
        use Node::*;
        if self.path.ends_with(".erb") || !node.location().as_slice().starts_with(b"<<") {
            return None;
        }
        // Only direct method statements, optionally assigned or used as a
        // receiver. Arguments, concatenation and conditional contexts stay fresh.
        let mut outer = node.location();
        let mut parents = self.parents.iter().rev().peekable();
        while let Some(call) = parents.peek().and_then(|p| p.as_call_node()) {
            if call.arguments().is_some()
                || call.block().is_some()
                || call.receiver()?.location().start() != node.location().start()
            {
                return None;
            }
            outer = call.location();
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
        // Extra statements or a call continuing below the terminator may
        // consume the blank lines. Require a standalone opening line.
        let tail = self.code.get(outer.end() as usize..first)?;
        if tail.matches('\n').count() != 1 || !tail.trim().is_empty() {
            return None;
        }
        let end = close.start() as usize;
        // Move the terminator up, then leave blank lines outside the string.
        // A test can observe later source locations without calling this method.
        let body = self.code.get(first..end)?;
        if !body.ends_with('\n') {
            return None;
        }
        let marker = text(&close).trim_end_matches(['\r', '\n']);
        if marker.is_empty() {
            return None;
        }
        let mut replacement = marker.to_owned();
        append_line_endings(&mut replacement, body);
        let index = self.edits.len();
        self.replace(first, end + marker.len(), &replacement, "StringLiteral");
        let loc = node.location();
        self.edits.get_mut(index)?.probe_span = Some(loc.start() as usize..loc.end() as usize);
        Some(())
    }

    fn assignment(&mut self, n: &Node) {
        macro_rules! operator {
            ($($kind:ident),*) => {$(
                if let Some(write)=n.$kind(){
                    let loc=write.binary_operator_loc();
                    if let Some(op)=arithmetic(text(&loc).trim_end_matches('=')){
                        let new=if text(&loc).ends_with('='){format!("{op}=")}else{op.to_owned()};
                        let update=matches!(text(&loc),"+="|"-=") && text(&write.value().location())=="1";
                        self.edit(loc,&new,if update {"UpdateOperator"}else{"AssignmentOperator"});
                    }
                    return
                }
            )*};
        }
        operator!(
            as_local_variable_operator_write_node,
            as_instance_variable_operator_write_node,
            as_index_operator_write_node,
            as_call_operator_write_node,
            as_class_variable_operator_write_node,
            as_global_variable_operator_write_node,
            as_constant_operator_write_node,
            as_constant_path_operator_write_node
        );
        macro_rules! logical {
            ($($kind:ident),*) => {$(
                if let Some(write)=n.$kind(){
                    let loc=write.operator_loc();
                    self.edit(write.operator_loc(),if text(&loc)=="||="{"&&="}else{"||="},"AssignmentOperator");
                    return
                }
            )*};
        }
        logical!(
            as_local_variable_and_write_node,
            as_local_variable_or_write_node,
            as_instance_variable_and_write_node,
            as_instance_variable_or_write_node,
            as_index_and_write_node,
            as_index_or_write_node,
            as_call_and_write_node,
            as_call_or_write_node,
            as_class_variable_and_write_node,
            as_class_variable_or_write_node,
            as_global_variable_and_write_node,
            as_global_variable_or_write_node,
            as_constant_and_write_node,
            as_constant_or_write_node,
            as_constant_path_and_write_node,
            as_constant_path_or_write_node
        );
    }

    fn call(&mut self, c: CallNode) {
        let Some(msg) = c.message_loc() else { return };
        let name = text(&msg);
        if dependency(&c) {
            return;
        }
        if self.rails {
            self.rails_call(&c, name)
        }
        if c.is_safe_navigation()
            && let Some(op) = c.call_operator_loc()
        {
            self.edit(op, ".", "OptionalChaining")
        }
        if c.is_attribute_write() {
            return;
        }
        if c.is_safe_navigation()
            && c.arguments().is_none()
            && c.block().is_none()
            && !self
                .parents
                .iter()
                .any(|p| matches!(p, Node::DefinedNode { .. }))
            && let Some(receiver) = c.receiver()
            && receiver.as_call_node().is_some()
        {
            let loc = c.location();
            self.leading_calls.push((
                loc.start() as usize,
                loc.end() as usize,
                receiver.location().as_slice().len(),
                "nil",
            ));
        }
        if c.receiver().is_some() && c.call_operator_loc().is_none() {
            if c.arguments().is_none() && matches!(name, "!" | "not" | "~" | "+" | "-") {
                self.edit(
                    msg,
                    match name {
                        "+" => "-",
                        "-" => "+",
                        _ => "",
                    },
                    "UnaryOperator",
                );
                return;
            }
            let alternatives: &[&str] = match name {
                "<" => &["<=", ">="],
                "<=" => &["<", ">"],
                ">" => &[">=", "<="],
                ">=" => &[">", "<"],
                "==" => &["!="],
                "!=" => &["=="],
                "===" => &["=="],
                "=~" => &["!~"],
                "!~" => &["=~"],
                _ => &[],
            };
            if !alternatives.is_empty() {
                self.boolean_result(&c.as_node())
            }
            for new in alternatives {
                self.edit(c.message_loc().unwrap(), new, "EqualityOperator")
            }
            if let Some(new) = arithmetic(name) {
                let bitwise = matches!(name, "&" | "|" | "^" | "<<" | ">>");
                self.edit(
                    msg,
                    new,
                    if bitwise {
                        "BitwiseOperator"
                    } else {
                        "ArithmeticOperator"
                    },
                );
            }
            return;
        }
        let receiver_name = c
            .receiver()
            .map(|r| text(&r.location()).trim_start_matches("::"));
        if (name == "Array" && receiver_name.is_none())
            || (name == "new" && receiver_name == Some("Array"))
        {
            let replacement = if c.arguments().is_some() {
                "[]"
            } else {
                "[nil]"
            };
            self.edit(c.location(), replacement, "ArrayDeclaration");
        }
        if matches!(name, "new" | "compile")
            && receiver_name == Some("Regexp")
            && let Some(arg) = c
                .arguments()
                .and_then(|args| args.arguments().iter().next())
                .and_then(|a| a.as_string_node())
            && arg.content_loc().as_slice() == arg.unescaped()
            && c.arguments()
                .is_some_and(|args| args.arguments().len() == 1)
        {
            self.regex(arg.content_loc(), false, None);
        }
        let new = match name {
            "all?" => "any?",
            "any?" => "all?",
            "none?" => "any?",
            "min" => "max",
            "max" => "min",
            "first" => "last",
            "last" => "first",
            "start_with?" => "end_with?",
            "end_with?" => "start_with?",
            "upcase" => "downcase",
            "downcase" => "upcase",
            "lstrip" => "rstrip",
            "rstrip" => "lstrip",
            "filter" | "select" => "reject",
            "reject" => "select",
            _ => "",
        };
        if let Some(receiver) = c.receiver() {
            if !new.is_empty() {
                self.edit(msg, new, "MethodExpression")
            }
            if matches!(
                name,
                "filter"
                    | "select"
                    | "sort"
                    | "sort_by"
                    | "reverse"
                    | "strip"
                    | "slice"
                    | "compact"
                    | "uniq"
            ) {
                self.edit(c.location(), text(&receiver.location()), "MethodExpression");
            }
            if name == "nil?" {
                self.edit(
                    c.location(),
                    &format!("!({})", text(&c.location())),
                    "NilGuard",
                )
            }
        }
        if c.receiver().is_some()
            || c.arguments().is_some()
            || c.block().is_some()
            || c.opening_loc().is_some()
        {
            // Typed Prism children can skip branch-enter hooks. Compare the
            // actual predicate span so calls in branch bodies still return nil.
            // Until only emits true, so its nil edit stays distinct.
            let predicate = self.parents.last().and_then(|p| {
                p.as_if_node()
                    .map(|n| n.predicate())
                    .or_else(|| p.as_unless_node().map(|n| n.predicate()))
                    .or_else(|| p.as_while_node().map(|n| n.predicate()))
            });
            if predicate.is_some_and(|p| {
                p.location().start() == c.location().start()
                    && p.location().end() == c.location().end()
            }) {
                return;
            }
            let statement = self
                .parents
                .last()
                .and_then(|p| p.as_statements_node())
                .is_some_and(|body| c.location().end() < body.location().end());
            self.edit(
                c.location(),
                if statement { ";" } else { "nil" },
                "CallExpression",
            );
        }
    }

    fn regex(&mut self, loc: Location, extended: bool, closing: Option<Location>) {
        // Match multi-byte escapes and group headers before punctuation.
        // Token scanning cannot resolve arbitrary dynamic patterns. A full
        // Onigmo syntax tree would be needed for scoped options and references.
        static TOKENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"\\(?:[pPuox]\{[^}]*\}|[kg]<[^>]*>|[kg]'[^']*'|(?s:.))",
                r"|\(\?(?:[=!]|<[=!]|<[A-Za-z_]\w*>|'[A-Za-z_]\w*'|[imx-]*[:)]|>|~)",
                r"|\[:\^?[[:alpha:]]+:\]",
                r"|\{(?:[0-9]+(?:,[0-9]*)?|,[0-9]+)\}\??",
                r"|[+*?][+?]?|(?s:.)",
            ))
            .unwrap()
        });
        let pattern = text(&loc);
        if pattern.contains("(?#")
            || pattern.contains("(?(")
            || pattern.contains(r"\c")
            || pattern.contains(r"\C-")
            || pattern.contains(r"\M-")
        {
            return;
        }
        let mut case = false;
        let mut wildcard = false;
        let mut spaces = false;
        let mut depth = 0usize;
        let mut skip = 0;
        for m in TOKENS.find_iter(pattern) {
            if m.start() < skip {
                continue;
            }
            let token = m.as_str();
            let following = &pattern[m.end()..];
            let start = loc.start() as usize + m.start();
            let end = start + token.len();
            if token.chars().count() == 1 {
                let ch = token.chars().next().unwrap();
                case |= ch.is_alphabetic();
                wildcard |= depth == 0 && ch == '.';
                spaces |= depth == 0 && ch.is_whitespace();
            }
            match token {
                "[" => {
                    if depth == 0 {
                        if let Some(after) = following.strip_prefix('^') {
                            if !after.starts_with('^') {
                                self.replace(start, start + 2, "[", "Regex")
                            }
                        } else {
                            self.replace(start, end, "[^", "Regex")
                        }
                    }
                    depth += 1;
                }
                "]" => depth = depth.saturating_sub(1),
                r"\w" | r"\W" | r"\d" | r"\D" | r"\s" | r"\S" | r"\h" | r"\H" => {
                    let value = &token[1..];
                    let flipped = if value.as_bytes()[0].is_ascii_lowercase() {
                        value.to_ascii_uppercase()
                    } else {
                        value.to_ascii_lowercase()
                    };
                    self.replace(start + 1, end, &flipped, "Regex");
                }
                _ if token.starts_with(r"\p{") || token.starts_with(r"\P{") => {
                    self.replace(
                        start + 1,
                        start + 2,
                        if token.as_bytes()[1] == b'p' {
                            "P"
                        } else {
                            "p"
                        },
                        "Regex",
                    );
                }
                _ if depth > 0 => {}
                "#" if extended => {
                    skip = following.find('\n').map_or(pattern.len(), |n| m.end() + n)
                }
                "^" | "$" | r"\A" | r"\z" | r"\Z" | r"\b" | r"\B" => {
                    self.replace(start, end, "", "Regex")
                }
                "(?=" | "(?<=" => self.replace(end - 1, end, "!", "Regex"),
                "(?!" | "(?<!" => self.replace(end - 1, end, "=", "Regex"),
                _ if token.starts_with("(?") && token.contains('x') => return,
                _ if token.starts_with(['+', '*', '?', '{']) => {
                    // Lazy/possessive suffixes belong to the quantifier. Removing
                    // just one character can accidentally create a new one.
                    if m.start() == 0 || pattern[..m.start()].ends_with(['(', '|']) {
                        continue;
                    }
                    if !matches!(token.trim_end_matches('?'), "{1}" | "{1,1}") {
                        self.replace(start, end, "", "Regex")
                    }
                    if let Some(bounds) = token
                        .trim_end_matches('?')
                        .strip_prefix('{')
                        .and_then(|s| s.strip_suffix('}'))
                    {
                        let (min, max) = bounds.split_once(',').unwrap_or((bounds, ""));
                        if let Ok(value) = min.parse::<u32>() {
                            let replacement = if value > 0 {
                                value - 1
                            } else if max == "0" {
                                continue;
                            } else {
                                1
                            };
                            self.replace(
                                start + 1,
                                start + 1 + min.len(),
                                &replacement.to_string(),
                                "Regex",
                            );
                        }
                    } else if token == "+" || token == "*" {
                        self.replace(start, end, if token == "+" { "*" } else { "+" }, "Regex")
                    }
                }
                _ => {}
            }
        }
        let Some(loc) = closing else { return };
        let flags = text(&loc);
        for (i, c) in flags.char_indices().skip(1) {
            let relevant = match c {
                'i' => case,
                'm' => wildcard,
                'x' => spaces && !pattern.contains('#'),
                _ => false,
            };
            if relevant && flags.matches(c).count() == 1 {
                let start = loc.start() as usize + i;
                self.replace(start, start + 1, "", "Regex")
            }
        }
    }
}

// With a single parameter and no other bindings, every local read names it.
// Reject anything outside literal branches, including calls that can observe locals.
fn condition_only(parameter: &Node, parent: Option<&Node>) -> bool {
    use Node::*;
    let Some(method) = parent.and_then(Node::as_def_node) else {
        return false;
    };
    if method
        .parameters()
        .is_none_or(|params| params.location().as_slice() != parameter.location().as_slice())
    {
        return false;
    }
    let Some(body) = method.body() else {
        return false;
    };
    let mut tested = false;
    fn safe(node: Node, tested: &mut bool) -> bool {
        match node {
            StatementsNode { .. } => node
                .as_statements_node()
                .unwrap()
                .body()
                .iter()
                .all(|n| safe(n, tested)),
            IfNode { .. } => {
                let branch = node.as_if_node().unwrap();
                *tested = true;
                branch.predicate().as_local_variable_read_node().is_some()
                    && branch
                        .statements()
                        .is_none_or(|s| safe(s.as_node(), tested))
                    && branch.subsequent().is_none_or(|s| safe(s, tested))
            }
            UnlessNode { .. } => {
                let branch = node.as_unless_node().unwrap();
                *tested = true;
                branch.predicate().as_local_variable_read_node().is_some()
                    && branch
                        .statements()
                        .is_none_or(|s| safe(s.as_node(), tested))
                    && branch
                        .else_clause()
                        .is_none_or(|s| safe(s.as_node(), tested))
            }
            ElseNode { .. } => node
                .as_else_node()
                .unwrap()
                .statements()
                .is_none_or(|s| safe(s.as_node(), tested)),
            TrueNode { .. }
            | FalseNode { .. }
            | NilNode { .. }
            | IntegerNode { .. }
            | StringNode { .. }
            | SymbolNode { .. } => true,
            _ => false,
        }
    }
    safe(body, &mut tested) && tested
}
