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

impl Catalog<'_, '_> {
    pub(super) fn rules(&mut self, n: &Node) {
        use Node::*;
        let loc = n.location();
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
                self.edit(
                    n.location(),
                    if text(&loc) == "0" { "1" } else { "0" },
                    "NumericLiteral",
                )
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
                } else if matches!(parent, Some(InterpolatedRegularExpressionNode { .. })) {
                    self.regex(s.content_loc());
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
                self.regex(rx.content_loc());
                self.flags(rx.closing_loc());
            }
            InterpolatedRegularExpressionNode { .. } => self.flags(
                n.as_interpolated_regular_expression_node()
                    .unwrap()
                    .closing_loc(),
            ),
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
            WhileNode { .. } => self.edit(
                n.as_while_node().unwrap().predicate().location(),
                "false",
                "ConditionalExpression",
            ),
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
            OptionalParameterNode { .. } => self.edit(
                n.as_optional_parameter_node().unwrap().value().location(),
                "nil",
                "DefaultArgument",
            ),
            OptionalKeywordParameterNode { .. } => self.edit(
                n.as_optional_keyword_parameter_node()
                    .unwrap()
                    .value()
                    .location(),
                "nil",
                "KeywordDefault",
            ),
            StatementsNode { .. } => match parent {
                Some(DefNode { .. }) => self.edit(loc, "nil", "MethodBody"),
                Some(BlockNode { .. }) => self.edit(loc, "nil", "BlockStatement"),
                Some(LambdaNode { .. }) => self.edit(loc, "nil", "ArrowFunction"),
                _ => {}
            },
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
            for value in ["true", "false"] {
                self.edit(p.location(), value, "ConditionalExpression")
            }
        }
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
        {
            self.regex(arg.content_loc());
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

    fn regex(&mut self, loc: Location) {
        let mut chars = text(&loc).char_indices();
        let mut in_class = false;
        while let Some((i, ch)) = chars.next() {
            let start = loc.start() as usize + i;
            if ch == '\\' {
                if let Some((_, escaped)) = chars.next() {
                    match escaped {
                        'w' | 'W' | 's' | 'S' | 'd' | 'D' => self.replace(
                            start + 1,
                            start + 2,
                            &if escaped.is_uppercase() {
                                escaped.to_lowercase().to_string()
                            } else {
                                escaped.to_uppercase().to_string()
                            },
                            "Regex",
                        ),
                        'A' | 'z' | 'Z' | 'b' | 'B' if !in_class => {
                            self.replace(start, start + 2, "", "Regex")
                        }
                        _ => {}
                    }
                }
            } else if ch == '[' && !in_class {
                in_class = true;
                if chars.as_str().starts_with('^') {
                    self.replace(start, start + 2, "[", "Regex")
                } else {
                    self.replace(start, start + 1, "[^", "Regex")
                }
            } else if ch == ']' {
                in_class = false
            } else if !in_class {
                match ch {
                    '{' => {
                        if let Some((bounds, _)) = chars.as_str().split_once('}') {
                            let (min, max) = bounds.split_once(',').unwrap_or((bounds, ""));
                            if !min.is_empty()
                                && min.bytes().all(|b| b.is_ascii_digit())
                                && max.bytes().all(|b| b.is_ascii_digit())
                                && let Ok(value) = min.parse::<u32>()
                            {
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
                                )
                            }
                        }
                    }
                    '^' | '$' => self.replace(start, start + 1, "", "Regex"),
                    '+' => self.replace(start, start + 1, "*", "Regex"),
                    '*' => self.replace(start, start + 1, "+", "Regex"),
                    '?' if !text(&loc)[..i].ends_with(['(', '+', '*', '?']) => {
                        self.replace(start, start + 1, "", "Regex")
                    }
                    _ => {}
                }
            }
        }
    }
    fn flags(&mut self, loc: Location) {
        for (i, c) in text(&loc).char_indices().skip(1) {
            if matches!(c, 'i' | 'm' | 'x') {
                let start = loc.start() as usize + i;
                self.replace(start, start + 1, "", "Regex")
            }
        }
    }
}
