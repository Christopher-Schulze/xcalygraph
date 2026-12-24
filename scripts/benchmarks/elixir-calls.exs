# Calls of Elixir sources as the compiler binds them, from its tracer events.
# Usage: elixir -r elixir-calls.exs -S mix ... with CALL_ROOT, CALLS and METHODS in the environment.
#   Functions, macros, imports and captures count; a call that a macro writes and whose name is not
#   in the line is left out.
# Used by measure-beam-oracle.sh.
defmodule CallTracer do
  @kinds [:remote_function, :remote_macro, :imported_function, :imported_macro]

  def start do
    # The table outlives the process that reads this file.
    caller = self()

    spawn(fn ->
      :ets.new(__MODULE__, [:named_table, :public, :bag])
      send(caller, :ready)
      Process.sleep(:infinity)
    end)

    receive do: (:ready -> :ok)
    Code.put_compiler_option(:tracers, [__MODULE__])
    System.at_exit(fn _ -> write() end)
  end

  def trace({kind, meta, module, name, arity}, env) when kind in @kinds, do: note(meta, module, name, arity, env)
  def trace({kind, meta, name, arity}, env) when kind in [:local_function, :local_macro], do: note(meta, env.module, name, arity, env)

  def trace({:on_module, bytecode, _}, env) do
    with {:ok, {_, [debug_info: {:debug_info_v1, _, {:elixir_v1, module, _}}]}} <- :beam_lib.chunks(bytecode, [:debug_info]) do
      for {{name, arity}, _, meta, clauses} <- module.definitions do
        lines = [meta[:line] | Enum.map(clauses, fn {meta, _, _, _} -> meta[:line] end)] |> Enum.filter(&is_integer/1)
        if lines != [], do: :ets.insert(__MODULE__, {{:made, env.module, name, arity}, {env.file, Enum.min(lines), Enum.max(lines)}})
      end
    end

    :ok
  end

  def trace(_, _), do: :ok

  defp note(meta, module, name, arity, env) do
    if line = meta[:line] || env.line, do: :ets.insert(__MODULE__, {:call, env.file, line, module, name, arity})
    :ok
  end

  defp write do
    root = Path.expand(System.fetch_env!("CALL_ROOT")) <> "/"
    inside = fn file -> String.starts_with?(file, root) and not String.contains?(file, "/deps/") and File.regular?(file) end
    calls = :ets.match_object(__MODULE__, {:call, :_, :_, :_, :_, :_}) |> Enum.filter(&inside.(elem(&1, 1)))
    texts = calls |> Enum.map(&elem(&1, 1)) |> Enum.uniq() |> Map.new(&{&1, &1 |> File.read!() |> String.split("\n") |> List.to_tuple()})

    rows =
      for {:call, file, line, module, name, arity} <- calls,
          line in 1..tuple_size(texts[file]),
          String.contains?(elem(texts[file], line - 1), Atom.to_string(name)),
          {_, {target, first, last}} <- :ets.lookup(__MODULE__, {:made, module, name, arity}),
          inside.(target) do
        Enum.join(["call", String.replace_prefix(file, root, ""), line, String.replace_prefix(target, root, ""), first, last, name], "\t") <> "\n"
      end

    File.write!(System.fetch_env!("CALLS"), rows |> Enum.uniq() |> Enum.sort())
    File.write!(System.fetch_env!("METHODS"), "")
  end
end

CallTracer.start()
