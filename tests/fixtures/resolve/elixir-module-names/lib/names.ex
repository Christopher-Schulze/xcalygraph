defmodule Shop.Names do
  use Shop.Check, id: "x", explanations: [check: "y"]

  alias Shop.Names.Collector
  alias Shop.Deep
  @collector Shop.Names.Collector
  @other Collector

  def run(a) do
    @collector.find(a, 1)
    @other.find(a, 1)
    __MODULE__.Collector.find(a, 1)
    Deep.Inner.go(a)
    f = &Deep.Inner.go/1
    context(a)
    a |> append(1)
    issue_for(a)
  end

  defp issue_for(a) do
    format_issue(a, message: "x", line: 1)
  end
end

defmodule Shop.Names.Collector do
  def find(a, b), do: a
end

defmodule Shop.Deep.Inner do
  def go(a), do: a
end

defmodule Shop.Noise do
  def find(a, b), do: a
  def go(a), do: a
  def context(a), do: a
  def append(a, b), do: a
  def format_issue(a, b), do: a
  def prepend(a, b), do: a
end
