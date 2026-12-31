defmodule Shop.LateError do
  defexception [:message, :day]
end

defmodule Shop.OwnError do
  defexception [:message]
  def exception(a), do: %__MODULE__{message: a}
end

defprotocol Shop.Size do
  def size(a)
end

defmodule Shop.Records do
  import Record
  require Record
  defrecordp :opts, [:indent, :line]
  Record.defrecordp(:info, type: nil)
  Record.defrecord(:user, name: "x")

  @finder Shop.Names.Collector

  def run(a) do
    b = opts(indent: 1, line: 2)
    c = info(type: 1)
    d = user(b, :name)
    e = Shop.LateError.exception(day: 1, message: "x")
    f = Shop.OwnError.exception(1)
    g = Shop.Size.impl_for!(a)
    a |> @finder.find(1)
    {b, c, d, e, f, g}
  end
end

defmodule Shop.Writer do
  defmacro __before_compile__(env) do
    quote do
      def written_late(a), do: a
    end
  end
end

defmodule Shop.Written do
  @before_compile Shop.Writer
  def run2(a), do: written_late(a)
end

defmodule Shop.Pages do
  require EEx
  EEx.function_from_file(:defp, :page_html, "page.eex", [:rows])
  def show(a), do: page_html(a)
end
