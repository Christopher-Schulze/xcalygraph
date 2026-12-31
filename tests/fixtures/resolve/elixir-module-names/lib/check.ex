defmodule Shop.Check do
  @valid [:a]
  defmacro __using__(opts) do
    base =
      if opts[:x] do
        quote do
          def base_x, do: 1
        end
      else
        quote do
          def base_x, do: 0
        end
      end

    quote do
      @behaviour Shop.Check
      alias Shop.Check
      import Shop.Check.Context, except: [build: 4]

      unquote(base)

      @impl true
      def format_issue(meta, opts) do
        Check.format_issue(meta, opts, 1)
      end

      @doc false
      defp append(issues, exec) do
        issues
      end

      defoverridable Shop.Check
    end
  end

  def format_issue(meta, opts, n) do
    meta
  end
end

defmodule Shop.Check.Context do
  def build(a), do: a
  def context(a), do: a
end
