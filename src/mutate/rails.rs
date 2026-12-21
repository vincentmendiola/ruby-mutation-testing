use super::*;
use ruby_prism::CallNode;

impl Catalog<'_, '_> {
    pub(super) fn rails_call(&mut self, c: &CallNode, name: &str) {
        let class = self.parents.iter().rev().find_map(|n| n.as_class_node());
        let base = class
            .as_ref()
            .and_then(|cls| cls.superclass())
            .map(|n| text(&n.location()).trim_start_matches("::"));
        let model = matches!(base, Some("ActiveRecord::Base" | "ApplicationRecord"));
        let controller = matches!(
            base,
            Some("ActionController::Base" | "ActionController::API" | "ApplicationController")
        );
        let job = matches!(base, Some("ActiveJob::Base" | "ApplicationJob"));
        let mailer = matches!(base, Some("ActionMailer::Base" | "ApplicationMailer"));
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
        let relation = model
            && (implicit
                || receiver == Some("all")
                || receiver.is_some_and(|r| {
                    r.starts_with("where(")
                        || r.starts_with("self.where(")
                        || r.starts_with("where.")
                        || r.starts_with("order(")
                }));
        if implicit
            && class
                .as_ref()
                .and_then(|cls| cls.body())
                .and_then(|n| n.as_statements_node())
                .is_some_and(|s| {
                    s.body()
                        .iter()
                        .any(|p| p.as_def_node().is_some_and(|d| text(&d.name_loc()) == name))
                })
        {
            return;
        }
        let replace = match name {
            "where" if relation && c.arguments().is_some() => Some(("where.not", "RailsWhere")),
            "not" if model && matches!(receiver, Some("where" | "self.where")) => {
                let r = c.receiver().unwrap().location();
                self.replace(
                    r.end() as usize,
                    c.message_loc().unwrap().end() as usize,
                    "",
                    "RailsWhereNot",
                );
                None
            }
            "order" if relation => Some(("reorder", "RailsOrder")),
            "reorder" if relation => Some(("order", "RailsReorder")),
            "find_by" if relation => Some(("find_by!", "RailsFindBy")),
            "find_by!" if relation => Some(("find_by", "RailsFindByBang")),
            "save" if model && implicit => Some(("save!", "RailsSave")),
            "save!" if model && implicit => Some(("save", "RailsSaveBang")),
            "update" if model && implicit => Some(("update!", "RailsUpdate")),
            "update!" if model && implicit => Some(("update", "RailsUpdateBang")),
            "destroy" if model && implicit => Some(("delete", "RailsDestroy")),
            "transaction" if (model && implicit) || receiver == Some("ActiveRecord::Base") => {
                Some(("tap", "RailsTransaction"))
            }
            "before_action" if controller && declaration => {
                Some(("after_action", "RailsBeforeAction"))
            }
            "after_action" if controller && declaration => {
                Some(("before_action", "RailsAfterAction"))
            }
            "require" if controller && receiver == Some("params") => {
                Some(("fetch", "RailsParameterRequired"))
            }
            "get" if routes && implicit => Some(("post", "RailsGet")),
            "post" if routes && implicit => Some(("get", "RailsPost")),
            "perform_later" if job && implicit => Some(("perform_now", "RailsPerformLater")),
            "perform_now" if job && implicit => Some(("perform_later", "RailsPerformNow")),
            "deliver_later" if mailer && receiver.is_some_and(|r| r.starts_with("mail(")) => {
                Some(("deliver_now", "RailsDeliverLater"))
            }
            "deliver_now" if mailer && receiver.is_some_and(|r| r.starts_with("mail(")) => {
                Some(("deliver_later", "RailsDeliverNow"))
            }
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
        let remove = match name {
            "scope" if declaration && model => "RailsScope",
            "default_scope" if declaration && model => "RailsDefaultScope",
            "validates" if declaration && model => "RailsValidates",
            "validate" if declaration && model => "RailsValidate",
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
                            "status:"
                                if controller
                                    && implicit
                                    && matches!(name, "render" | "redirect_to") =>
                            {
                                self.edit(
                                    pair.value().location(),
                                    ":internal_server_error",
                                    "RailsResponseStatus",
                                )
                            }
                            "dependent:"
                                if model
                                    && declaration
                                    && matches!(name, "has_many" | "has_one" | "belongs_to") =>
                            {
                                self.edit(pair.value().location(), ":nullify", "RailsDependent")
                            }
                            "optional:" if model && declaration && name == "belongs_to" => self
                                .edit(
                                    pair.value().location(),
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
                                if model && declaration && name == "validates" =>
                            {
                                self.edit(
                                    pair.value().location(),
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
                            self.edit(
                                pair.value().location(),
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
