defprotocol Shop.Priced do
  def price(item)
end

defmodule Shop.Row do
  defstruct [:amount]

  defimpl Shop.Priced do
    def price(row), do: round_up(row.amount)
    defp round_up(amount), do: amount
  end
end

defmodule Shop.Cell do
  defstruct [:amount]
end

defimpl Shop.Priced, for: Shop.Cell do
  def price(cell), do: round_up(cell.amount)
  defp round_up(amount), do: amount + 1
end

defmodule Shop.Till do
  alias Shop.{Cell, Priced}

  def total(item), do: Priced.price(item)
  def direct(cell), do: Shop.Priced.Shop.Cell.price(cell)
end
