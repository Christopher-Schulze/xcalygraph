defmodule Shop.Ctx do
  def prepend(a, b \\ nil), do: a
  def clear(a), do: a
end
defmodule Shop.Render do
  alias Shop.{Ctx, Names}
  import Ctx, only: [clear: 1, prepend: 2]
  def go2(a) do
    prepend(a, 1) |> clear()
  end
end
