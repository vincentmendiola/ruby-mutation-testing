# frozen_string_literal: true

require "action_view"
require "json"

# Use the same scanner as the Rails compiler. Record only the input bytes
# copied by add_code and add_expression, never output-buffer boilerplate.
class MappedTemplate < ActionView::Template::Handlers::ERB::Erubi
  attr_reader :regions

  def initialize(input)
    @regions = []
    @tags = []
    input.b.scan(::Erubi::Engine::DEFAULT_REGEXP) do |kind, ruby|
      next if kind == "%"
      @tags << [Regexp.last_match.begin(2), kind == "#" ? nil : ruby]
    end
    super(input)
    raise "unmapped ERB tag" unless @tags.empty?
  end

  private

  def add_code(code)
    trace(code) { super }
  end

  def add_expression(indicator, code)
    trace(code) { super }
  end

  def trace(code)
    offset, ruby = @tags.shift || raise("unexpected compiler fragment")
    before = src.bytesize
    yield
    return if !ruby || ruby.strip.empty?
    # The compiler can fold indentation and a newline into a code tag.
    start = src.byteslice(before..).b.rindex(code.b)
    inner = code.b.index(ruby)
    raise "unresolved ERB source mapping at byte #{offset}" unless start && inner
    @regions << [before + start + inner, offset, ruby.bytesize]
  end
end

template = MappedTemplate.new(STDIN.read)
# Template-level yield and return are legal inside Action View's render method.
RubyVM::InstructionSequence.compile("def __rmt_template__\n#{template.src}\nend")
puts JSON.generate([template.src, template.regions])
