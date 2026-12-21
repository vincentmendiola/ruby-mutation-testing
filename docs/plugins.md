# Ruby extensions

Load a trusted Ruby file with `--plugin config/mutations.rb`. A directory loads its immediate `*.rb` files in filename order. In `.ruby-mutation.json`, use `"plugin": ["config/mutations.rb"]`. The CLI's `--plugin` replaces that configured list. Use `--append-plugin` to add another file or directory after it.

Each file registers at least one handler. The following example ignores mutation of a particular literal, checks an active edit, and observes the selected runner and final report. Remove any unused methods.

```ruby
class ProjectRules
  def ignore(path, source, edit)
    return unless path == "app/services/age.rb"
    literal = source.byteslice(edit.fetch("start")...edit.fetch("end"))
    "Fixed legal age" if literal == "18"
  end

  def check(request)
    # Return a diagnostic only for a type error introduced by this edit.
    ProjectTypeCheck.new_diagnostic(request.fetch("active"))
  end

  def before_run(request)
    warn "Running #{request.fetch('runner')}"
  end

  def after_run(_request, results)
    warn "#{results.length} tests completed"
  end

  def report(result)
    warn "#{result.fetch('files').size} files reported"
  end

  def close
    # Release resources owned by this instance.
  end
end

RubyMutationTesting.register("project", ProjectRules.new)
```

`ProjectTypeCheck` represents your own checker. Use the project's existing type-checking configuration. Compare baseline diagnostics with diagnostics for the active mutation. If the checker cannot run, raise an error. A returned nonempty string marks a compile error. Returning `nil` allows execution.

## Hook contracts

- `ignore` receives the project-relative path, original UTF-8 source, and a hash with string keys `start`, `end`, `replacement`, `operator`, `ignored` and `static_site`. Offsets are zero-based bytes and the end is exclusive. A nonempty reason ignores the edit. Return `nil` to defer to the next handler. An existing ignore is preserved.
- `check` runs before an active mutant's tests. The baseline skips it. The first returned reason ends checking.
- `before_run` and `after_run` wrap Minitest or RSpec. Request keys are strings. They include `runner`, `worker`, `files` and optionally `active`. Completed test rows use symbol keys, including `:id` and `:status`. Treat hook inputs as read-only. Use `close` for cleanup on errors.
- `report` receives the completed report with string keys. The report can include project sources. Keep any additional output local unless publishing is authorized.

Registrations run in load order. Use `replace: true` to deliberately replace a named registration. Accidental duplicate names, empty directories, invalid hook returns and files without a registration fail explicitly. After-run and close hooks run in reverse order. A forced process kill can prevent cleanup.

Handlers are created separately for each discovery file, worker run and final report. Avoid relying on shared process state. Keep project settings in the registration file or pass them to a handler's constructor. Extension files execute as Ruby with the local user's permissions.
