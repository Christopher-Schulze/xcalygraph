# Calls of Elixir sources as the compiler binds them, from its tracer events.
# Usage: elixir -r elixir-calls.exs -S mix ... with CALL_ROOT, CALLS, METHODS and COMPILED in the
#   environment. Functions, macros, imports and captures count; a call that a macro writes and whose
#   name is no word of the line is left out, as is a function that calls itself. A function that a
#   macro writes stands at its definition in the `quote` of that macro. COMPILED gets the lines of
#   all definitions that were compiled.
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
    :ets.insert(__MODULE__, {{:file, env.module}, env.file})

    with {:ok, {_, [debug_info: {:debug_info_v1, _, {:elixir_v1, module, _}}]}} <- :beam_lib.chunks(bytecode, [:debug_info]) do
      for {{name, arity}, _, meta, clauses} <- module.definitions do
        lines = [meta[:line] | Enum.map(clauses, fn {meta, _, _, _} -> meta[:line] end)] |> Enum.filter(&is_integer/1)
        if lines != [], do: :ets.insert(__MODULE__, {{:made, env.module, name, arity}, {env.file, lines, written_by(meta)}})
      end
    end

    :ok
  end

  def trace(_, _), do: :ok

  # The module of the macro; `insert/1` of `def insert(row, opts \\ [])` has `:elixir_def` in front.
  defp written_by(meta), do: meta |> Keyword.get_values(:context) |> List.last()

  # A function that calls itself is no relation between two functions.
  defp note(meta, module, name, arity, env) do
    line = meta[:line] || env.line
    own = module == env.module and env.function == {name, arity}
    if line && not own, do: :ets.insert(__MODULE__, {:call, env.file, line, module, name, arity})
    :ok
  end

  # File and lines of a function; one that a macro wrote stands in the `quote` of that macro.
  defp places(module, name, arity) do
    for {_, {file, lines, context}} <- :ets.lookup(__MODULE__, {:made, module, name, arity}) do
      with true <- context not in [nil, module],
           [{_, source}] <- :ets.lookup(__MODULE__, {:file, context}),
           [_ | _] = found <- for({^name, least, most, line} <- quoted(source), arity in least..most, do: line) do
        {source, found}
      else
        _ -> {file, lines}
      end
    end
  end

  # Name, least and greatest number of arguments and line of each definition inside of a `quote`.
  defp quoted(file) do
    case :ets.lookup(__MODULE__, {:quoted, file}) do
      [{_, found}] ->
        found

      [] ->
        {:ok, tree} = file |> File.read!() |> Code.string_to_quoted()
        {_, found} = Macro.prewalk(tree, [], &quotes/2)
        found = Enum.uniq(found)
        :ets.insert(__MODULE__, {{:quoted, file}, found})
        found
    end
  end

  defp quotes({:quote, _, _} = node, found) do
    {_, found} = Macro.prewalk(node, found, &definitions/2)
    {node, found}
  end

  defp quotes(node, found), do: {node, found}

  defp definitions({kind, meta, [head | _]} = node, found) when kind in [:def, :defp, :defmacro, :defmacrop] do
    head = with {:when, _, [head | _]} <- head, do: head

    case head do
      {name, _, arguments} when is_atom(name) and name != :unquote ->
        arguments = if is_list(arguments), do: arguments, else: []
        defaults = Enum.count(arguments, &match?({:\\, _, _}, &1))
        {node, [{name, length(arguments) - defaults, length(arguments), meta[:line]} | found]}

      _ ->
        {node, found}
    end
  end

  defp definitions(node, found), do: {node, found}

  defp named?(text, name), do: Regex.match?(~r/(?<!\w)#{Regex.escape(Atom.to_string(name))}(?![\w?!])/u, text)

  defp write do
    root = Path.expand(System.fetch_env!("CALL_ROOT")) <> "/"
    short = &String.replace_prefix(&1, root, "")
    inside = fn file -> String.starts_with?(file, root) and not String.contains?(file, "/deps/") and File.regular?(file) end
    calls = :ets.match_object(__MODULE__, {:call, :_, :_, :_, :_, :_}) |> Enum.filter(&inside.(elem(&1, 1)))
    texts = calls |> Enum.map(&elem(&1, 1)) |> Enum.uniq() |> Map.new(&{&1, &1 |> File.read!() |> String.split("\n") |> List.to_tuple()})

    rows =
      for {:call, file, line, module, name, arity} <- calls,
          line in 1..tuple_size(texts[file]),
          named?(elem(texts[file], line - 1), name),
          {target, lines} <- places(module, name, arity),
          inside.(target) do
        Enum.join(["call", short.(file), line, short.(target), Enum.min(lines), Enum.max(lines), name], "\t") <> "\n"
      end

    compiled =
      for {{:made, module, name, arity}, {file, own, _}} <- :ets.tab2list(__MODULE__),
          {target, lines} <- [{file, own} | places(module, name, arity)],
          inside.(target),
          line <- lines do
        "#{short.(target)}\t#{line}\n"
      end

    File.write!(System.fetch_env!("CALLS"), rows |> Enum.uniq() |> Enum.sort())
    File.write!(System.fetch_env!("METHODS"), "")
    File.write!(System.fetch_env!("COMPILED"), compiled |> Enum.uniq() |> Enum.sort())
  end
end

CallTracer.start()
