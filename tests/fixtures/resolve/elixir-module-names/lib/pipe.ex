defmodule Shop.Pipe do
  @finder Shop.Names.Collector
  def one(a), do: a |> @finder.find(1)
  def two(a), do: @finder.find(a, 1)
  def three(a), do: a |> Shop.Names.Collector.find(1)
  def four(a) do
    a
    |> @finder.find(1)
  end
end
