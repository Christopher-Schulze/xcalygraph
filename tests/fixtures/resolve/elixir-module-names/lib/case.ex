defmodule Shop.Case do
  use ExUnit.CaseTemplate

  using do
    quote do
      import Shop.Case
      import Shop.Deep.Inner
    end
  end

  def serve(a), do: a
end

defmodule Shop.CaseTest do
  use Shop.Case, async: true

  def run_it(a) do
    serve(a)
    go(a)
  end
end

defmodule Shop.Plain do
  use Shop.Names

  def run_it(a) do
    run(a)
  end
end
