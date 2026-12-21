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
            IntegerNode { .. } | FloatNode { .. } => self.edit(
                n.location(),
                if text(&loc) == "0" { "1" } else { "0" },
                "NumericLiteral",
            ),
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
            WhileNode { .. } => self.condition(n.as_while_node().unwrap().predicate()),
            UntilNode { .. } => self.condition(n.as_until_node().unwrap().predicate()),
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
                self.edit(msg, "", "UnaryOperator");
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
                    '^' | '$' => self.replace(start, start + 1, "", "Regex"),
                    '+' => self.replace(start, start + 1, "*", "Regex"),
                    '*' => self.replace(start, start + 1, "+", "Regex"),
                    '?' => {
                        if !text(&loc)[..i].ends_with(['(', '+', '*', '?']) {
                            self.replace(start, start + 1, "", "Regex")
                        }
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
