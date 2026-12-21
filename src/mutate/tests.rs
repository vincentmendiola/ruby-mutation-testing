use super::*;

fn assert_edit(src: &str, path: &str, id: &str, original: &str, expected: &str) {
    let edits = generate(path, src, true).unwrap();
    let m = edits
        .iter()
        .find(|m| m.operator == id && &src[m.start..m.end] == original && m.replacement == expected)
        .unwrap_or_else(|| panic!("missing {id} {original} -> {expected} in {src}: {edits:?}"));
    let mut changed = src.to_string();
    changed.replace_range(m.start..m.end, &m.replacement);
    assert!(
        ruby_prism::parse(changed.as_bytes()).is_success(),
        "{changed}"
    );
}

#[test]
fn exact_spans_and_grammar() {
    for (src, id, before, after) in [
        ("def adult?(age) = age >= 18", "EqualityOperator", ">=", ">"),
        ("ö = a + b", "ArithmeticOperator", "+", "-"),
        ("flags << 3", "BitwiseOperator", "<<", ">>"),
        ("x += 1", "UpdateOperator", "+=", "-="),
        ("o[i()] *= 7", "AssignmentOperator", "*=", "/="),
        ("@x ||= y", "AssignmentOperator", "||=", "&&="),
        ("a && b", "LogicalOperator", "&&", "||"),
        ("if a; b; end", "ConditionalExpression", "a", "false"),
        ("x unless ready?", "ConditionalExpression", "ready?", "true"),
        ("x ? y : z", "ConditionalExpression", "x", "true"),
        ("while x; y; end", "ConditionalExpression", "x", "false"),
        ("(1..4)", "Range", "..", "..."),
        ("!foo", "UnaryOperator", "!", ""),
        ("['hi']", "ArrayDeclaration", "['hi']", "[]"),
        ("f({a: 1})", "ObjectLiteral", "{a: 1}", "{}"),
        ("false", "BooleanLiteral", "false", "true"),
        ("'hello'", "StringLiteral", "'hello'", "\"\""),
        (
            "x = \"hi #{who}\"",
            "StringLiteral",
            "\"hi #{who}\"",
            "\"\"",
        ),
        ("s = <<~TXT\nhi\nTXT\n", "StringLiteral", "hi\n", ""),
        (":hello", "SymbolLiteral", ":hello", ":__rmt_mutated__"),
        ("->(x) { x + 1 }", "ArrowFunction", "x + 1", "nil"),
        ("xs.map { |x| x + 1 }", "BlockStatement", "x + 1", "nil"),
        ("def f(x=1,y: 2); x; end", "DefaultArgument", "1", "nil"),
        ("def f(x=1,y: 2); x; end", "KeywordDefault", "2", "nil"),
        ("def f; return x; end", "MethodBody", "return x", "nil"),
        ("def f; yield; x; end", "Delegation", "yield", "nil"),
        ("def f; return x; y; end", "ControlFlow", "return x", "nil"),
        (
            "begin; foo; rescue; bar; ensure; baz; end",
            "Rescue",
            "bar",
            "raise",
        ),
        (
            "begin; foo; rescue; bar; ensure; baz; end",
            "Ensure",
            "baz",
            "nil",
        ),
        ("xs.all?(&:odd?)", "MethodExpression", "all?", "any?"),
        ("x = foo()", "CallExpression", "foo()", "nil"),
        ("x&.value", "OptionalChaining", "&.", "."),
        ("x.nil?", "NilGuard", "x.nil?", "!(x.nil?)"),
        (r"/\A[a-z]+\d?$/i", "Regex", "[", "[^"),
        (r"/\A[a-z]+\d?$/i", "Regex", "d", "D"),
        (r"/\A[a-z]+\d?$/i", "Regex", "i", ""),
        (r"/#{prefix}\d+/", "Regex", "+", "*"),
    ] {
        assert_edit(src, "file.rb", id, before, after)
    }
}

#[test]
fn no_keyword_hash_or_comment_edits() {
    let src = "f(key: 'a >= b') # 1 == 2";
    let edits = generate("x.rb", src, false).unwrap();
    assert!(edits.iter().all(|m| !matches!(
        m.operator.as_str(),
        "ObjectLiteral" | "EqualityOperator" | "SymbolLiteral"
    )));
    assert!(generate("x.rb", "def incomplete(", false).is_err());
}

#[test]
fn selective_directives() {
    let src = "# Stryker disable next-line EqualityOperator: equivalent\na == b\nx == y\n# RMT disable all\ntrue\n# RMT restore all\nfalse";
    let edits = generate("x.rb", src, false)
        .unwrap()
        .into_iter()
        .filter(|m| m.operator != "ConditionalExpression")
        .collect::<Vec<_>>();
    assert_eq!(
        edits
            .iter()
            .map(|m| m.ignored.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("equivalent"),
            None,
            Some("disabled by directive"),
            None
        ]
    );
}

#[test]
fn rails_dsl_needs_evidence() {
    let cases = [
        (
            "ApplicationRecord",
            "validates :age, presence: true",
            "RailsValidates",
            "validates :age, presence: true",
            "nil",
        ),
        (
            "ApplicationRecord",
            "belongs_to :owner, optional: true",
            "RailsAssociationOptional",
            "true",
            "false",
        ),
        (
            "ActiveRecord::Base",
            "where(active: true)",
            "RailsWhere",
            "where",
            "where.not",
        ),
        (
            "ActiveRecord::Base",
            "where.not(active: true)",
            "RailsWhereNot",
            ".not",
            "",
        ),
        (
            "ApplicationRecord",
            "order(age: :asc)",
            "RailsOrderDirection",
            ":asc",
            ":desc",
        ),
        (
            "ApplicationController",
            "before_action :authenticate",
            "RailsBeforeAction",
            "before_action",
            "after_action",
        ),
        (
            "ApplicationController",
            "params.require(:user)",
            "RailsParameterRequired",
            "require",
            "fetch",
        ),
        (
            "ApplicationController",
            "render status: :ok",
            "RailsResponseStatus",
            ":ok",
            ":internal_server_error",
        ),
        (
            "ApplicationJob",
            "retry_on StandardError",
            "RailsRetry",
            "retry_on StandardError",
            "nil",
        ),
        (
            "ApplicationMailer",
            "mail(to: user).deliver_later",
            "RailsDeliverLater",
            "deliver_later",
            "deliver_now",
        ),
    ];
    for (base, body, id, before, after) in cases {
        let src = format!("class X < {base}\n{body}\nend");
        assert_edit(&src, "app/x.rb", id, before, after);
        for (source, enabled) in [(&src, false), (&src.replace(base, "Other"), true)] {
            assert!(
                generate("app/x.rb", source, enabled)
                    .unwrap()
                    .iter()
                    .all(|m| !m.operator.starts_with("Rails"))
            );
        }
    }
    assert_edit(
        "Rails.application.routes.draw do\n get 'x'\nend",
        "config/routes.rb",
        "RailsGet",
        "get",
        "post",
    );
    let unrelated = "class A < ApplicationRecord; def self.where(x); x; end; where(a: 1); repo.where(a: 2); end";
    assert!(
        generate("app/x.rb", unrelated, true)
            .unwrap()
            .iter()
            .all(|m| m.operator != "RailsWhere")
    );
}

#[test]
fn activation_matches_isolated_mutants() {
    let src = "def check(x) = x >= 18 && x < 21";
    let edits = generate("a.rb", src, false).unwrap();
    let instrumented = instrument(src, &edits.iter().enumerate().collect::<Vec<_>>()).unwrap();
    assert_eq!(
        instrumented.matches("::ENV['RMT_ACTIVE']").count(),
        edits.len()
    );
    let mut script = format!("{instrumented}\noriginal = method(:check)\n");
    for (i, edit) in edits.iter().enumerate() {
        let mut changed = src.to_owned();
        changed.replace_range(edit.start..edit.end, &edit.replacement);
        script.push_str(&format!("{changed}\nENV['RMT_ACTIVE']='{i}'\n[0,17,18,20,21,22].each {{ |x| raise '{i}' unless original.call(x) == check(x) }}\n"));
    }
    script
        .push_str("ENV.delete('RMT_ACTIVE'); raise unless original.call(18) && !original.call(21)");
    let out = Command::new("ruby").args(["-e", &script]).output().unwrap();
    assert!(
        out.status.success(),
        "{}\n{script}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn erb_compiler_maps_only_original_tags() {
    let src =
        "é >= <%# ignored >= %><%%= x >= y %><% if age >= 18 %><%= x >= 2 %><%= x >= 2 %><% end %>";
    let edits = generate("views/_age.html.erb", src, true).unwrap();
    let starts: Vec<_> = edits
        .iter()
        .filter(|m| m.operator == "EqualityOperator" && m.replacement == ">")
        .map(|m| m.start)
        .collect();
    assert_eq!(
        starts,
        src.match_indices(">=")
            .skip(3)
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    );
    let mut changed = src.to_string();
    changed.replace_range(starts[1]..starts[1] + 2, ">");
    validate_erb(&changed).unwrap();
    assert!(validate_erb("<% if x %>").is_err());
}

#[test]
fn rails_inheritance_aliases_and_scoped_receivers() {
    let src = "class Account < ApplicationRecord; end\nclass Admin < Account; end\nPerson = Admin\nPerson.where(active: true).joins(:posts).order(id: :asc)";
    assert_edit(
        src,
        "app/models/account.rb",
        "RailsJoins",
        "joins",
        "left_joins",
    );
    assert_edit(
        src,
        "app/models/account.rb",
        "RailsOrderDirection",
        ":asc",
        ":desc",
    );
    let unrelated = "class Account < ApplicationRecord; def f(repo); repo.where(active: true).order(id: :asc); end; end";
    assert!(
        !generate("x.rb", unrelated, true)
            .unwrap()
            .iter()
            .any(|m| m.operator.starts_with("Rails"))
    );
    let concern = "module Published; extend ActiveSupport::Concern; included do; validates :title, presence: true; end; end";
    assert_edit(
        concern,
        "app/models/concerns/published.rb",
        "RailsValidates",
        "validates :title, presence: true",
        "nil",
    );
    assert!(
        !generate("lib/other.rb", concern, true)
            .unwrap()
            .iter()
            .any(|m| m.operator.starts_with("Rails"))
    );
    assert_edit(
        "class UserJob < ApplicationJob; retry_on IOError, attempts: 5; end",
        "job.rb",
        "RailsRetryAttempts",
        "5",
        "1",
    );
    assert_edit(
        "class Invoice; include ActiveModel::Validations; validates :number; end",
        "invoice.rb",
        "RailsValidates",
        "validates :number",
        "nil",
    );
}

#[test]
fn partial_switches_preserve_short_circuit_evidence() -> Result<()> {
    let source = "def eligible(enabled, age)\n  audit()\n  enabled && age >= 18\nend\n";
    let edits = generate("age.rb", source, false)?;
    let list = edits.iter().enumerate().collect::<Vec<_>>();
    assert!(instrument(source, &list).is_none());
    let (ruby, placed) = instrument_partial(source, &list).unwrap();
    let find = |op: &str| edits.iter().position(|m| m.operator == op).unwrap();
    assert!(!placed.contains(&find("MethodBody")));
    let comparison = find("EqualityOperator");
    assert!(placed.contains(&comparison));
    let marker = format!("::ENV['RMT_ACTIVE'] == '{comparison}'");
    let col = ruby.lines().nth(2).unwrap().find(&marker).unwrap();
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("age.rb");
    std::fs::write(&file, ruby)?;
    let out=Command::new("ruby").env_remove("RMT_ACTIVE").args(["-rcoverage","-e",r#"
        def audit; end
        file = File.realpath(ARGV[0])
        Coverage.start(branches: true)
        load file
        hits = lambda do
          branches = Coverage.peek_result.fetch(file).fetch(:branches)
          key = branches.keys.find { |kind, _, line, col, *| kind == :if && line == 3 && col == ARGV[1].to_i }
          branches.fetch(key).values.sum
        end
        raise if eligible(false, 18) || hits.call != 0
        raise unless eligible(true, 18) && hits.call == 1
        ENV["RMT_ACTIVE"] = ARGV[2]
        raise if eligible(true, 18)
    "#]).arg(file).arg(col.to_string()).arg(comparison.to_string()).output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn expression_context_and_constructor_rules() {
    for (src, id, old, new) in [
        ("-price", "UnaryOperator", "-", "+"),
        ("+price", "UnaryOperator", "+", "-"),
        ("-42", "UnaryOperator", "-", "+"),
        ("a < b", "ConditionalExpression", "a < b", "false"),
        ("x && a == b", "ConditionalExpression", "a == b", "true"),
        ("x || a == b", "ConditionalExpression", "a == b", "false"),
        ("until ok; run; end", "ConditionalExpression", "ok", "true"),
        (
            "for n in items; puts n; end",
            "ConditionalExpression",
            "items",
            "[]",
        ),
        (
            "case x; when 1; yes; end",
            "ConditionalExpression",
            "yes",
            "nil",
        ),
        (
            "case x; in Integer if check; ok; end",
            "ConditionalExpression",
            "check",
            "false",
        ),
        ("value rescue 0", "Rescue", "value rescue 0", "value"),
        ("Array.new(3)", "ArrayDeclaration", "Array.new(3)", "[]"),
        ("Array(source)", "ArrayDeclaration", "Array(source)", "[]"),
        ("Regexp.new('a{2,5}')", "Regex", "2", "1"),
        ("Regexp.compile('^abc')", "Regex", "^", ""),
    ] {
        assert_edit(src, "app.rb", id, old, new)
    }
    for src in [
        "require_relative 'app'",
        "load 'app'",
        "require 'foo'",
        "autoload :A, 'a'",
    ] {
        assert!(generate("app.rb", src, false).unwrap().is_empty(), "{src}")
    }
    let src = "while a < b; step; end";
    assert!(
        !generate("app.rb", src, false)
            .unwrap()
            .iter()
            .any(|m| m.operator == "ConditionalExpression" && m.replacement == "true")
    );
}

#[test]
fn regex_tokens_do_not_mutate_escape_payloads_or_suffixes() -> Result<()> {
    for source in [
        r"/\u{61}\x41\\d\?\*\+\^\$/",
        r"/\./m",
        r"/\ /x",
        r"/(?# ?*+^$)abc/",
        r"/(?<name>a)\k<name>/",
        r#"Regexp.new("\\d")"#, // Ruby string unescaping changes byte positions.
        r"Regexp.new('abc+', Regexp::EXTENDED)",
    ] {
        let edits = generate("pattern.rb", source, false)?;
        assert!(
            !edits.iter().any(|m| m.operator == "Regex"),
            "{source}: {edits:?}"
        );
    }
    for (source, expected) in [
        (r"/\d/ixm", vec![("d", "D")]),
        (r"/[[:alpha:]*+?$]/", vec![("[", "[^")]),
        (r"/[^a-z]/", vec![("[^", "[")]),
        (r"/\p{Lu}\P{Nd}/", vec![("p", "P"), ("P", "p")]),
        (
            r"/a??b+?c*?d++e*+f?+/",
            vec![
                ("??", ""),
                ("+?", ""),
                ("*?", ""),
                ("++", ""),
                ("*+", ""),
                ("?+", ""),
            ],
        ),
        (r"/a{1}/", vec![("1", "0")]),
        (r"/a{2,4}?/", vec![("{2,4}?", ""), ("2", "1")]),
        (r"/a{,4}/", vec![("{,4}", "")]),
        (
            r"/(?<=a)b(?=c)(?!d)(?<!x)/",
            vec![("=", "!"), ("=", "!"), ("!", "="), ("!", "=")],
        ),
        (r"/é .b/imx", vec![("i", ""), ("m", ""), ("x", "")]),
        ("/a # $^?+*\nb/x", vec![]),
    ] {
        let edits = generate("pattern.rb", source, false)?;
        let actual = edits
            .iter()
            .filter(|m| m.operator == "Regex")
            .map(|m| (&source[m.start..m.end], m.replacement.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{source}");
    }
    Ok(())
}

#[test]
fn regex_mutations_change_real_ruby_matches() -> Result<()> {
    let mut script = String::new();
    for (source, old, new, value) in [
        (r"/\p{Lu}/", "p", "P", "A"),
        (r"/[\d]/", "d", "D", "3"),
        (r"/[^abc]/", "[^", "[", "a"),
        (r"/a(?=b)/", "=", "!", "ab"),
        (r"/(?<!x)a/", "!", "=", "xa"),
        (r"/a{2,4}?/", "{2,4}?", "", "a"),
        (r"/^a++b/", "++", "", "aab"),
        (r"/a.b/m", "m", "", "a\\nb"),
        (r"/abc/i", "i", "", "ABC"),
        (r"/a b/x", "x", "", "ab"),
        (r"Regexp.new('\d+')", "d", "D", "4"),
    ] {
        let edits = generate("pattern.rb", source, false)?;
        let edit = edits
            .iter()
            .find(|m| {
                m.operator == "Regex" && &source[m.start..m.end] == old && m.replacement == new
            })
            .unwrap();
        let mut changed = source.to_owned();
        changed.replace_range(edit.start..edit.end, new);
        script.push_str(&format!(
            "raise if {source}.match?(\"{value}\") == {changed}.match?(\"{value}\")\n"
        ));
    }
    let out = Command::new("ruby").args(["-e", &script]).output()?;
    assert!(
        out.status.success(),
        "{}\n{script}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn erb_uses_project_bundle_when_present() -> Result<()> {
    let root = tempfile::tempdir()?;
    assert_eq!(erb_command(root.path()).get_args().len(), 0);
    std::fs::write(root.path().join("Gemfile"), "")?;
    assert_eq!(
        erb_command(root.path()).get_args().next().unwrap(),
        "-rbundler/setup"
    );
    Ok(())
}

#[test]
fn erb_probe_coordinates_are_compiled_and_line_sensitive() -> Result<()> {
    let src = "é <%= 3 > 1 ? 'yes' : 'no' %>";
    let edits = generate("show.html.erb", src, true)?;
    let strings: Vec<_> = edits
        .iter()
        .filter(|m| m.operator == "StringLiteral")
        .enumerate()
        .collect();
    let (template, markers) = instrument_erb(src, &strings)?.unwrap();
    let (compiled, _) = compile_erb(&template)?;
    assert_eq!(markers.len(), 2);
    for (id, line, col) in markers {
        assert_eq!(col, 0);
        assert!(
            compiled
                .lines()
                .nth(line - 1)
                .unwrap()
                .starts_with(&format!("::ENV['RMT_ACTIVE'] == '{id}' ?"))
        );
    }
    assert!(instrument_erb(&format!("{src}<%= __LINE__ %>"), &strings).is_err());
    Ok(())
}

#[test]
fn rails_aliases_follow_lexical_scope_and_shadowing() -> Result<()> {
    let src = "module A
  Model = ApplicationRecord
  module Inner
    Model.where(a: 1)
  end
end
module B
  class Model; end
  Model.where(b: 2)
  ::A::Model.where(c: 3)
end
Model.where(d: 4)
class A::Record < ApplicationRecord; end
module A
  class Record
    where(e: 5)
  end
end";
    let calls: Vec<_> = generate("app/models/a.rb", src, true)?
        .into_iter()
        .filter(|m| m.operator == "RailsWhere")
        .map(|m| src[m.start..].lines().next().unwrap())
        .collect();
    assert_eq!(calls, ["where(a: 1)", "where(c: 3)", "where(e: 5)"]);
    Ok(())
}
