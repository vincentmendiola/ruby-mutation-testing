# Mutation catalog

Run `ruby-mutation-testing discover` to inspect each edit's original path, operator ID, location, replacement and status. Use `--exclude EqualityOperator,RailsWhere` to disable operators by ID. For a local exception, use `# RMT disable next-line EqualityOperator: equivalent for this domain` above the expression. A region starts with `# RMT disable all` and ends with `# RMT restore all`. The parser recognizes Ruby comments, including the `Stryker` prefix.

Discovery keeps one edit per distinct source result in a file. For example, deleting either `!` in `!!value` keeps the first edit and its original ID. If a call is the entire predicate of an `if`, `unless`, ternary or `while`, the `false` conditional edit already skips that call and takes the same branch as `nil`. Discovery keeps `false` in that case.

In an `&&` chain used directly as a condition, replacing the first call with `nil` skips every call in the chain, just like replacing the condition with `false`. Discovery keeps the whole-condition edit when available. The left edit remains if the whole edit is filtered out or disabled, or if dropping the right side could change a local binding, implicit block parameter or `__LINE__` value. Calls in `||` expressions keep their distinct edits. When an `&&` chain forms the entire method or block body, the first call's `nil` edit can match an active `nil` body edit. A whole-expression `false` edit still returns a different value. Regenerate saved ID lists after upgrading so every shard uses the same catalog.

For a single-line method or block body such as `x.update if x.ready?`, replacing the body with `nil` skips both calls, as does forcing the guard off. Discovery prefers the active body edit. Replacing only `x.update` with `nil` still calls the predicate, so it remains separate. Guards with bindings, complex calls or alternative branches keep both edits.

## Mapping from StrykerJS 10.2.0

The [upstream registry](https://github.com/stryker-mutator/stryker-js/blob/v10.2.0/packages/instrumenter/src/mutators/mutate.ts) has 18 entries. The [Ruby rules](../src/mutate/rules.rs) follow the operator families below. They adapt language semantics and do not reproduce every JavaScript replacement.

| Operator ID | Ruby edits |
| --- | --- |
| ArithmeticOperator | Swap addition/subtraction and multiplication/division. Change remainder and exponentiation to multiplication. |
| ArrayDeclaration | Empty populated arrays or populate empty arrays. Cover `Array(x)` and `Array.new`. |
| ArrowFunction | Replace the lambda body with `nil` while retaining its parameters. |
| AssignmentOperator | Change compound arithmetic, bitwise, shift and short-circuit writes without duplicating receiver evaluation. |
| BitwiseOperator | Swap bitwise AND/OR and left/right shifts. Change XOR to AND. Ruby has no unsigned right shift operator. |
| BlockStatement | Replace an ordinary block body with `nil`. |
| BooleanLiteral | Flip true and false. |
| CallExpression | Replace calls with `nil` or remove a non-final statement. Exclude implicit module loading calls. For chains of safe reads without arguments or blocks, prefer the outermost active `nil` edit when skipping the suffix preserves bindings and observable line numbers. |
| ConditionalExpression | Force condition outcomes, remove case branches, prevent loop entry and neutralize comparison operands in logical expressions. |
| EqualityOperator | Change comparison boundaries and direction, equality and match operators. Ruby case equality changes to ordinary equality. |
| LogicalOperator | Swap `&&` / `||` and `and` / `or`. Ruby has no JavaScript nullish coalescing operator. |
| MethodExpression | Swap collection predicates, filters, first/last, min/max, case and string boundaries. Remove sorting, slicing and other transformations. JavaScript date setters have no general Ruby equivalent. |
| ObjectLiteral | Clear or populate explicit hashes, without rewriting keyword argument syntax. |
| OptionalChaining | Replace Ruby safe navigation with ordinary dispatch. |
| Regex | Change anchors, character classes, escape classes, quantifiers and flags in regex literals. Also inspect literal patterns in `Regexp.new` and `Regexp.compile`. |
| StringLiteral | Clear strings, interpolation and heredocs or populate empty quoted strings. For plain heredocs in standalone method statements, move the terminator up and keep blank lines after it so later source locations stay unchanged. Skip dependency paths and ordinary string hash keys. |
| UnaryOperator | Swap signs and remove negation or bitwise complement. |
| UpdateOperator | Swap `+= 1` and `-= 1`. Ruby has no postfix increment or decrement. |

Ruby also uses `NumericLiteral`, `Range`, `SymbolLiteral`, `MethodBody`, `DefaultArgument`, `KeywordDefault`, `ControlFlow`, `Delegation`, `Rescue`, `Ensure` and `NilGuard`. `NumericLiteral` replaces zero with one and other values with zero, preserving the Ruby type. For example, `0e0` becomes `1.0`, `2.5` becomes `0.0` and `0` becomes `1`. Exact duplicate edits appear once. A Rails-specific edit takes priority over an identical generic edit.

For a method with one parameter defaulting to `false`, discovery skips the `nil` replacement when the body uses the parameter only as a direct `if`, `unless` or ternary condition with literal branches. The `true` replacement remains. Calls and other uncertain uses keep both edits.

### Regex scope

[StrykerJS selects level 1](https://github.com/stryker-mutator/stryker-js/blob/v10.2.0/packages/instrumenter/src/mutators/regex-mutator.ts) from [Weapon RegeX 2.0](https://github.com/stryker-mutator/weapon-regex/blob/v2.0.0/README.md#supported-mutators). Ruby covers the seven families in that level through source tokens. It removes beginning and end anchors, negates bracket classes, predefined classes and Unicode properties, removes whole quantifiers including lazy or possessive suffixes, and reverses positive and negative lookahead and lookbehind.

Additional mutations change repetition counts and selected Ruby flags. For example, the runner removes `m` when it sees an unescaped wildcard outside a class. It skips comments in extended mode, escaped punctuation, named backreference payloads and Unicode code point escapes. It avoids deleting an exact single repetition such as `{1}`.

Discovery does not evaluate dynamic patterns. For constructors it requires one literal argument whose source bytes match the Ruby string value. For interpolated patterns it inspects static fragments, skipping class-bearing patterns and flag edits. It conservatively skips inline comments, conditional groups, control escapes and parts requiring extended-mode scope tracking. This token pass cannot prove semantic equivalence or model every Onigmo option. The `regex_tokens_do_not_mutate_escape_payloads_or_suffixes` and `regex_mutations_change_real_ruby_matches` tests check spans and actual Ruby matching outcomes.

## Rails

Rails mode turns on automatically when the project contains `config/application.rb` or `config/environment.rb`. Use `--rails` for other layouts. [Rails rules](../src/mutate/rails.rs) use lexical evidence such as direct framework base classes, conventional application bases, local inheritance, Active Model validation includes, concerns under Rails concern paths and known receiver chains. They skip recognized local overrides. They cannot resolve arbitrary cross-file aliases, dynamically generated methods or runtime dispatch. Check the discovered edits when project APIs reuse Rails names.

Each entry below is an exact exclusion ID.

| Area | Rules |
| --- | --- |
| Query predicates and ordering | RailsWhere, RailsWhereNot, RailsOrder, RailsReorder, RailsOrderDirection, RailsJoins, RailsLeftJoins |
| Query reductions | RailsRemoveLimit, RailsRemoveOffset, RailsRemoveDistinct, RailsRemoveLock, RailsRemoveIncludes, RailsRemoveGroup, RailsRemoveHaving |
| Finders and persistence | RailsFind, RailsFindBy, RailsFindByBang, RailsCreate, RailsCreateBang, RailsSave, RailsSaveBang, RailsUpdate, RailsUpdateBang, RailsDestroy, RailsTransaction |
| Model declarations | RailsScope, RailsDefaultScope, RailsEnum, RailsHasMany, RailsHasOne, RailsBelongsTo, RailsAssociationOptional, RailsDependent |
| Validation and lifecycle | RailsValidate, RailsValidates, RailsValidationOption, RailsCallback, RailsCondition |
| Controller filters | RailsBeforeAction, RailsAfterAction, RailsAroundAction, RailsSkipBeforeAction, RailsFilterActions |
| Requests and responses | RailsParameterRequired, RailsPermittedParameters, RailsRedirect, RailsHeadStatus, RailsResponseStatus |
| Routes and Active Support | RailsGet, RailsPost, RailsConstraints, RailsRouteConstraints, RailsBlank, RailsPresent, RailsAgo, RailsFromNow |
| Jobs and delivery | RailsQueueAs, RailsPerformNow, RailsPerformLater, RailsDiscard, RailsRetry, RailsRetryAttempts, RailsRetryWait, RailsMail, RailsDeliverNow, RailsDeliverLater |

Use isolated test databases, queues and mail delivery adapters. Mutating a transaction, a job schedule or a delivery call can change side effects.

## ERB and verification

The [Action View adapter](../src/mutate/erb.rb) compiles a whole ERB template. Only spans copied from an individual Ruby tag can be edited. This allows control flow to cross tags without altering markup, generated buffer operations or escaped delimiters. The adapter checks byte equality against the template, including multibyte text. Unresolved compiler fragments fail discovery.

Run `cargo test --lib mutate` for the [catalog checks](../src/mutate/tests.rs). They exercise exact spans, changed syntax, Rails and unrelated receivers, directives, template mapping, activation and same-line short circuits. The operator table describes implemented behavior. Individual rules still need application-specific review for dynamically dispatched code.

### ERB coverage

Discovery and validation activate Bundler when the project has a Gemfile. The baseline inserts switches only for expressions mapped entirely into one original ERB tag, then recompiles the template with Action View to locate each branch. A newline inside the switch keeps its column independent of the virtual path and locals that Rails adds at runtime. The compiler rejects probes when the generated Ruby contains `__LINE__`, since inserting lines could change the result. Mutant runs use the original template with one edit.
