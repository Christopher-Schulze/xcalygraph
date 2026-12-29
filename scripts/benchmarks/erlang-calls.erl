%% Calls of Erlang sources as the preprocessor and the parser of OTP read them.
%% Usage: escript erlang-calls.erl ROOT CALLS METHODS COMPILED
%%   A call belongs to the function with its module, name and arity; calls with a computed module or
%%   name are left out. Headers are searched beside the source, in `include` directories and in the
%%   applications of ERL_LIBS. A function that calls itself is left out. COMPILED gets the lines of
%%   all clauses that the preprocessor kept.
%% Used by measure-beam-oracle.sh.
-mode(compile).

main([Given, Calls, Methods, Compiled]) ->
    Root = filename:absname(Given),
    Files = [File || File <- filelib:wildcard(Root ++ "/**/*.erl"),
             string:find(File, "/deps/") =:= nomatch, string:find(File, "/_build/") =:= nomatch],
    Includes = lists:usort([filename:dirname(File) || File <- filelib:wildcard(Root ++ "/**/*.hrl")]),
    Parsed = [{File, forms(File, [filename:dirname(File), filename:dirname(filename:dirname(File)) | Includes])} || File <- Files],
    Modules = lists:foldl(fun({File, Forms}, Known) ->
        case [Name || {attribute, _, module, Name} <- Forms] of
            [Name | _] -> maps:update_with(Name, fun(Others) -> [{File, functions(File, Forms)} | Others] end,
                                           [{File, functions(File, Forms)}], Known);
            [] -> Known
        end end, #{}, Parsed),
    Rows = lists:usort(lists:append([calls(File, Forms, Modules) || {File, Forms} <- Parsed])),
    Texts = maps:from_list([{File, list_to_tuple(lines(File))} || File <- Files]),
    Out = [io_lib:format("call\t~ts\t~b\t~ts\t~b\t~b\t~ts~n",
                         [short(Root, File), Line, short(Root, Target), First, Last, atom_to_list(Name)])
           || {File, Line, {Target, First, Last}, Name} <- Rows, written(Name, Line, maps:get(File, Texts))],
    ok = file:write_file(Calls, unicode:characters_to_binary(Out)),
    ok = file:write_file(Methods, <<>>),
    Clauses = lists:usort([{File, line(At)} || {File, Forms} <- Parsed, {function, _, _, _, Heads} <- Forms, {clause, At, _, _, _} <- Heads]),
    ok = file:write_file(Compiled, unicode:characters_to_binary([io_lib:format("~ts\t~b~n", [short(Root, File), Line]) || {File, Line} <- Clauses])).

lines(File) ->
    {ok, Text} = file:read_file(File),
    binary:split(Text, <<"\n">>, [global]).

%% A call out of a macro stands in another line.
written(Name, Line, Lines) when Line =< tuple_size(Lines) ->
    binary:match(element(Line, Lines), atom_to_binary(Name)) =/= nomatch;
written(_, _, _) -> false.

short(Root, File) -> string:prefix(File, Root ++ "/").

forms(File, Includes) ->
    {ok, Forms} = epp:parse_file(File, [{includes, Includes}, {macros, [{'TEST', true}]}]),
    {Own, _} = lists:foldl(fun
        ({attribute, _, file, {Path, _}}, {Kept, _}) -> {Kept, filename:absname(Path) =:= File};
        (Form, {Kept, true}) -> {[Form | Kept], true};
        (_, State) -> State
    end, {[], true}, Forms),
    lists:reverse(Own).

line(Anno) -> erl_anno:line(Anno).

functions(File, Forms) ->
    maps:from_list([{{Name, Arity}, {File, line(Anno), lists:max([line(At) || {clause, At, _, _, _} <- Clauses])}}
                    || {function, Anno, Name, Arity, Clauses} <- Forms]).

calls(File, Forms, Modules) ->
    Own = functions(File, Forms),
    Imported = maps:from_list([{Function, Module} || {attribute, _, import, {Module, Functions}} <- Forms, Function <- Functions]),
    Self = case [Name || {attribute, _, module, Name} <- Forms] of [Name | _] -> Name; [] -> undefined end,
    Local = fun(Name, Arity) ->
        case Own of
            #{{Name, Arity} := Found} -> [Found];
            _ -> case Imported of
                #{{Name, Arity} := Module} -> remote(Module, Name, Arity, Modules);
                _ -> []
            end
        end end,
    Remote = fun(Module, Name, Arity) ->
        case Module of
            Self -> maps:values(maps:with([{Name, Arity}], Own));
            _ -> remote(Module, Name, Arity, Modules)
        end end,
    [{File, Line, Target, Name} || {function, _, Around, Count, Clauses} <- Forms,
        {Line, Name, Targets} <- walk(Clauses, Local, Remote, []), Target <- Targets,
        Target =/= maps:get({Around, Count}, Own)].

remote(Module, Name, Arity, Modules) ->
    [Found || {_, Functions} <- maps:get(Module, Modules, []), {Key, Found} <- maps:to_list(Functions), Key =:= {Name, Arity}].

walk({call, _, {atom, At, Name}, Arguments}, Local, Remote, Known) ->
    walk(Arguments, Local, Remote, [{line(At), Name, Local(Name, length(Arguments))} | Known]);
walk({call, _, {remote, _, {atom, _, Module}, {atom, At, Name}}, Arguments}, Local, Remote, Known) ->
    walk(Arguments, Local, Remote, [{line(At), Name, Remote(Module, Name, length(Arguments))} | Known]);
walk({'fun', At, {function, Name, Arity}}, Local, _, Known) when is_atom(Name) ->
    [{line(At), Name, Local(Name, Arity)} | Known];
walk({'fun', _, {function, {atom, _, Module}, {atom, At, Name}, {integer, _, Arity}}}, _, Remote, Known) ->
    [{line(At), Name, Remote(Module, Name, Arity)} | Known];
walk(Form, Local, Remote, Known) when is_tuple(Form) ->
    walk(tuple_to_list(Form), Local, Remote, Known);
walk([First | Rest], Local, Remote, Known) ->
    walk(Rest, Local, Remote, walk(First, Local, Remote, Known));
walk(_, _, _, Known) -> Known.
