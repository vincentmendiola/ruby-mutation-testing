use super::*;
use ruby_prism::CallNode;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Component {
    Record,
    Controller,
    Mailer,
    Job,
    Validation,
    #[default]
    Unknown,
}
use Component::*;

#[derive(Default, Clone)]
struct Scope<'pr> {
    component: Component,
    overrides: HashSet<&'pr str>,
}

#[derive(Default)]
pub(super) struct Context<'pr> {
    // Limit inference to declarations visible in this file. Do not guess
    // unknown receivers from suffixes or execute an app during discovery.
    constants: HashMap<String, Scope<'pr>>,
    stack: Vec<(String, Scope<'pr>)>,
}

impl<'pr> Context<'pr> {
    fn lookup(&self, name: &str) -> String {
        if let Some(absolute) = name.strip_prefix("::") {
            return absolute.to_owned();
        }
        let first = name.split("::").next().unwrap();
        for (owner, _) in self.stack.iter().rev() {
            if self.constants.contains_key(&format!("{owner}::{first}")) {
                return format!("{owner}::{name}");
            }
        }
        name.to_owned()
    }

    fn declaration(&self, name: &str) -> String {
        match self.stack.last() {
            Some((owner, _)) if !name.contains("::") => format!("{owner}::{name}"),
            _ => self.lookup(name),
        }
    }

    fn resolve(&self, name: &str) -> Scope<'pr> {
        let key = self.lookup(name);
        let name = key.as_str();
        if let Some(scope) = self.constants.get(name) {
            return scope.clone();
        }
        let component = match name {
            "ActiveRecord::Base" | "ApplicationRecord" => Record,
            "ActionController::Base" | "ActionController::API" | "ApplicationController" => {
                Controller
            }
            "ActiveJob::Base" | "ApplicationJob" => Job,
            "ActionMailer::Base" | "ApplicationMailer" => Mailer,
            _ => Unknown,
        };
        Scope {
            component,
            ..Scope::default()
        }
    }
    pub(super) fn enter(&mut self, node: &Node<'pr>, path: &str) {
        if let Some(write) = node.as_constant_write_node() {
            let value = self.resolve(text(&write.value().location()));
            self.constants
                .insert(self.declaration(text(&write.name_loc())), value);
            return;
        }
        let (name, body, mut scope) = if let Some(c) = node.as_class_node() {
            (
                c.constant_path(),
                c.body(),
                c.superclass()
                    .map(|base| self.resolve(text(&base.location())))
                    .unwrap_or_default(),
            )
        } else if let Some(m) = node.as_module_node() {
            (m.constant_path(), m.body(), Scope::default())
        } else {
            return;
        };
        let key = self.declaration(text(&name.location()));
        if let Some(previous) = self.constants.get(&key) {
            scope.overrides.extend(&previous.overrides);
            if node.as_class_node().and_then(|c| c.superclass()).is_none() {
                scope.component = previous.component;
            }
        }
        if let Some(stmts) = body.and_then(|n| n.as_statements_node()) {
            for stmt in stmts.body().iter() {
                if let Some(d) = stmt.as_def_node() {
                    scope.overrides.insert(text(&d.name_loc()));
                } else if let Some(a) = stmt.as_alias_method_node() {
                    scope
                        .overrides
                        .insert(text(&a.new_name().location()).trim_start_matches(':'));
                } else if let Some(c) = stmt.as_call_node()
                    && c.receiver().is_none()
                    && let Some(arg) = c
                        .arguments()
                        .and_then(|args| args.arguments().iter().next())
                {
                    let target = text(&arg.location());
                    match (c.message_loc().map(|m| text(&m)), target) {
                        (Some("include"), "ActiveModel::Model" | "ActiveModel::Validations")
                            if scope.component == Unknown =>
                        {
                            scope.component = Validation
                        }
                        (Some("extend"), "ActiveSupport::Concern")
                            if path.contains("app/models/concerns/") =>
                        {
                            scope.component = Record
                        }
                        (Some("extend"), "ActiveSupport::Concern")
                            if path.contains("app/controllers/concerns/") =>
                        {
                            scope.component = Controller
                        }
                        (Some("alias_method"), _) => {
                            scope.overrides.insert(target.trim_start_matches(':'));
                        }
                        _ => {}
                    }
                }
            }
        }
        self.constants.insert(key.clone(), scope.clone());
        self.stack.push((key, scope));
    }
    pub(super) fn leave(&mut self) {
        self.stack.pop();
    }
}

impl Catalog<'_, '_> {
    fn edit_keyword(&mut self, pair: &ruby_prism::AssocNode, replacement: &str, operator: &str) {
        let value = pair.value();
        if value.as_implicit_node().is_some() {
            let key = pair.key().location();
            let expanded = format!("{} {replacement}", text(&key));
            self.edit(key, &expanded, operator)
        } else {
            self.edit(value.location(), replacement, operator)
        }
    }

    pub(super) fn rails_call(&mut self, c: &CallNode, name: &str) {
        let current = self.context.stack.last().map(|(_, scope)| scope);
        let component = current.map_or(Unknown, |s| s.component);
        let model = component == Record;
        let controller = component == Controller;
        let job = component == Job;
        let mailer = component == Mailer;
        let receiver = c
            .receiver()
            .map(|r| text(&r.location()).trim_start_matches("::"));
        let implicit = matches!(receiver, None | Some("self"));
        let declaration = implicit
            && !self
                .parents
                .iter()
                .rev()
                .take_while(|p| p.as_class_node().is_none())
                .any(|p| p.as_def_node().is_some());
        let routes = self.path.ends_with("config/routes.rb")
            && self.parents.iter().any(|p| {
                p.as_call_node().is_some_and(|call| {
                    call.receiver()
                        .is_some_and(|r| text(&r.location()) == "Rails.application.routes")
                })
            });
        let mut root = c.receiver();
        while let Some(link) = root.as_ref().and_then(|r| r.as_call_node()) {
            if !matches!(
                link.message_loc().map(|m| text(&m)),
                Some(
                    "where"
                        | "not"
                        | "order"
                        | "reorder"
                        | "joins"
                        | "left_joins"
                        | "includes"
                        | "all"
                        | "limit"
                        | "offset"
                        | "select"
                        | "distinct"
                        | "group"
                        | "having"
                        | "lock"
                        | "set"
                )
            ) {
                break;
            }
            root = link.receiver();
        }
        let root_name = root.as_ref().map(|r| text(&r.location()));
        let explicit = root_name
            .filter(|s| *s != "self")
            .map(|s| self.context.resolve(s));
        let known = explicit.as_ref().or(current);
        let relation = known.is_some_and(|s| s.component == Record);
        let scheduled = known.is_some_and(|s| s.component == Job);
        if known.is_some_and(|s| s.overrides.contains(name)) {
            return;
        }
        let delivery = c
            .receiver()
            .and_then(|n| n.as_call_node())
            .is_some_and(|call| {
                call.receiver()
                    .is_some_and(|n| self.context.resolve(text(&n.location())).component == Mailer)
                    || (mailer
                        && call.receiver().is_none()
                        && call.message_loc().is_some_and(|m| text(&m) == "mail"))
            });
        let parameters = controller
            && c.receiver()
                .and_then(|n| n.as_call_node())
                .is_some_and(|call| {
                    call.receiver().is_none()
                        && call.message_loc().is_some_and(|m| text(&m) == "params")
                });
        let replace = match name {
            "where" if relation && c.arguments().is_some() => Some(("where.not", "RailsWhere")),
            "not"
                if relation
                    && c.receiver()
                        .and_then(|r| r.as_call_node())
                        .is_some_and(|r| {
                            r.message_loc().is_some_and(|m| text(&m) == "where")
                                && r.arguments().is_none()
                        }) =>
            {
                let r = c.receiver().unwrap().location();
                self.replace(
                    r.end() as usize,
                    c.message_loc().unwrap().end() as usize,
                    "",
                    "RailsWhereNot",
                );
                None
            }
            "joins" if relation => Some(("left_joins", "RailsJoins")),
            "left_joins" if relation => Some(("joins", "RailsLeftJoins")),
            "find" if relation => Some(("find_by_id", "RailsFind")),
            "create" if relation => Some(("create!", "RailsCreate")),
            "create!" if relation => Some(("create", "RailsCreateBang")),
            "order" if relation => Some(("reorder", "RailsOrder")),
            "reorder" if relation => Some(("order", "RailsReorder")),
            "find_by" if relation => Some(("find_by!", "RailsFindBy")),
            "find_by!" if relation => Some(("find_by", "RailsFindByBang")),
            "save" if model && implicit => Some(("save!", "RailsSave")),
            "save!" if model && implicit => Some(("save", "RailsSaveBang")),
            "update" if model && implicit => Some(("update!", "RailsUpdate")),
            "update!" if model && implicit => Some(("update", "RailsUpdateBang")),
            "destroy" if model && implicit => Some(("delete", "RailsDestroy")),
            "transaction" if relation && c.block().is_some() && c.arguments().is_none() => {
                Some(("tap", "RailsTransaction"))
            }
            "before_action" if controller && declaration => {
                Some(("after_action", "RailsBeforeAction"))
            }
            "after_action" if controller && declaration => {
                Some(("before_action", "RailsAfterAction"))
            }
            "require" if parameters => Some(("fetch", "RailsParameterRequired")),
            "get" if routes && implicit => Some(("post", "RailsGet")),
            "post" if routes && implicit => Some(("get", "RailsPost")),
            "perform_later" if scheduled => Some(("perform_now", "RailsPerformLater")),
            "perform_now" if scheduled => Some(("perform_later", "RailsPerformNow")),
            "deliver_later" if delivery => Some(("deliver_now", "RailsDeliverLater")),
            "deliver_now" if delivery => Some(("deliver_later", "RailsDeliverNow")),
            "blank?" if receiver.is_some() && (model || controller || job || mailer) => {
                Some(("present?", "RailsBlank"))
            }
            "present?" if receiver.is_some() && (model || controller || job || mailer) => {
                Some(("blank?", "RailsPresent"))
            }
            "ago" if receiver.is_some_and(duration) => Some(("from_now", "RailsAgo")),
            "from_now" if receiver.is_some_and(duration) => Some(("ago", "RailsFromNow")),
            _ => None,
        };
        if let Some((replacement, id)) = replace {
            self.edit(c.message_loc().unwrap(), replacement, id)
        }
        if relation
            && matches!(
                name,
                "limit" | "offset" | "distinct" | "lock" | "includes" | "group" | "having"
            )
        {
            let new = receiver.unwrap_or("all");
            self.edit(
                c.location(),
                new,
                &format!("RailsRemove{}", name[..1].to_ascii_uppercase() + &name[1..]),
            );
        }
        let remove = match name {
            "has_many" if model && declaration => "RailsHasMany",
            "has_one" if model && declaration => "RailsHasOne",
            "belongs_to" if model && declaration => "RailsBelongsTo",
            "around_action" if controller && declaration => "RailsAroundAction",
            "skip_before_action" if controller && declaration => "RailsSkipBeforeAction",
            "queue_as" if job && declaration => "RailsQueueAs",
            "scope" if declaration && model => "RailsScope",
            "default_scope" if declaration && model => "RailsDefaultScope",
            "validates" if declaration && matches!(component, Record | Validation) => {
                "RailsValidates"
            }
            "validate" if declaration && matches!(component, Record | Validation) => {
                "RailsValidate"
            }
            "enum" if declaration && model => "RailsEnum",
            "before_save" | "after_save" | "before_create" | "after_create"
            | "before_validation" | "after_validation" | "after_commit" | "after_rollback"
            | "before_destroy" | "after_destroy" | "before_update" | "after_update"
                if model && declaration =>
            {
                "RailsCallback"
            }
            "redirect_to" if controller && implicit => "RailsRedirect",
            "permit" | "expect"
                if controller
                    && receiver
                        .is_some_and(|r| r == "params" || r.starts_with("params.require(")) =>
            {
                "RailsPermittedParameters"
            }
            "retry_on" if job && declaration => "RailsRetry",
            "discard_on" if job && declaration => "RailsDiscard",
            "constraints" if routes && implicit => "RailsConstraints",
            "mail" if mailer && implicit => "RailsMail",
            _ => "",
        };
        if !remove.is_empty() {
            self.edit(c.location(), "nil", remove)
        }
        if let Some(args) = c.arguments() {
            for arg in args.arguments().iter() {
                if name == "head" && controller && implicit && arg.as_symbol_node().is_some() {
                    self.edit(arg.location(), ":internal_server_error", "RailsHeadStatus")
                }
                if let Some(options) = arg.as_keyword_hash_node() {
                    for option in options.elements().iter() {
                        let Some(pair) = option.as_assoc_node() else {
                            continue;
                        };
                        let key = pair.key().location();
                        let value = pair.value().location();
                        match text(&key) {
                            "only:" | "except:"
                                if controller
                                    && declaration
                                    && matches!(
                                        name,
                                        "before_action"
                                            | "after_action"
                                            | "around_action"
                                            | "skip_before_action"
                                    ) =>
                            {
                                self.edit(
                                    pair.key().location(),
                                    if text(&key) == "only:" {
                                        "except:"
                                    } else {
                                        "only:"
                                    },
                                    "RailsFilterActions",
                                )
                            }
                            "constraints:" if routes && implicit => {
                                self.edit_keyword(&pair, "{}", "RailsRouteConstraints")
                            }
                            "attempts:" if job && declaration && name == "retry_on" => {
                                self.edit_keyword(&pair, "1", "RailsRetryAttempts")
                            }
                            "wait:" if job && declaration && name == "retry_on" => {
                                self.edit_keyword(&pair, "0", "RailsRetryWait")
                            }
                            "status:"
                                if controller
                                    && implicit
                                    && matches!(name, "render" | "redirect_to") =>
                            {
                                self.edit_keyword(
                                    &pair,
                                    ":internal_server_error",
                                    "RailsResponseStatus",
                                )
                            }
                            "dependent:"
                                if model
                                    && declaration
                                    && matches!(name, "has_many" | "has_one" | "belongs_to") =>
                            {
                                self.edit_keyword(&pair, ":nullify", "RailsDependent")
                            }
                            "optional:" if model && declaration && name == "belongs_to" => self
                                .edit_keyword(
                                    &pair,
                                    if text(&value) == "true" {
                                        "false"
                                    } else {
                                        "true"
                                    },
                                    "RailsAssociationOptional",
                                ),
                            "if:" | "unless:" if (model || controller) && !remove.is_empty() => {
                                self.edit(
                                    pair.key().location(),
                                    if text(&key) == "if:" {
                                        "unless:"
                                    } else {
                                        "if:"
                                    },
                                    "RailsCondition",
                                )
                            }
                            "presence:" | "uniqueness:" | "allow_nil:" | "allow_blank:"
                                if matches!(component, Record | Validation)
                                    && declaration
                                    && name == "validates" =>
                            {
                                self.edit_keyword(
                                    &pair,
                                    if text(&value) == "true" {
                                        "false"
                                    } else {
                                        "true"
                                    },
                                    "RailsValidationOption",
                                )
                            }
                            _ => {}
                        }
                        if relation
                            && matches!(name, "order" | "reorder")
                            && matches!(text(&value), ":asc" | ":desc")
                        {
                            self.edit_keyword(
                                &pair,
                                if text(&value) == ":asc" {
                                    ":desc"
                                } else {
                                    ":asc"
                                },
                                "RailsOrderDirection",
                            )
                        }
                    }
                }
            }
        }
    }
}
fn duration(s: &str) -> bool {
    s.split_once('.').is_some_and(|(n, unit)| {
        n.parse::<u64>().is_ok()
            && matches!(
                unit,
                "seconds"
                    | "minutes"
                    | "hours"
                    | "days"
                    | "weeks"
                    | "months"
                    | "years"
                    | "second"
                    | "minute"
                    | "hour"
                    | "day"
                    | "week"
                    | "month"
                    | "year"
            )
    })
}
