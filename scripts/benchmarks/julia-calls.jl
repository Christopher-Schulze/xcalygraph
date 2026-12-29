# Calls of Julia sources by the bindings of the loaded package: every method of the called function
# that takes the number of arguments counts, since the types decide at run time.
# Usage: julia --project=ROOT julia-calls.jl ROOT PACKAGE CALLS METHODS
#   Left out are names that the enclosing function binds itself and functions of other packages that
#   the package extends: `length(queue)` may run any of them.
# Used by measure-julia-oracle.sh.
using Base.JuliaSyntax: JuliaSyntax, SyntaxNode, kind, children, @K_str

const ROOT = realpath(ARGS[1])
const PACKAGE = Base.require(Main, Symbol(ARGS[2]))

inside(path) = startswith(path, ROOT * "/")
place(path) = relpath(path, ROOT)

"The modules of a package with the files that define something in them."
function modules(found::Vector{Module}, m::Module)
    m in found && return found
    push!(found, m)
    for name in names(m; all=true, imported=false)
        isdefined(m, name) || continue
        value = getfield(m, name)
        value isa Module && parentmodule(value) === m && value !== m && modules(found, value)
    end
    found
end

"The module each file belongs to: the one that owns most of the methods written in it."
function owners(all)
    counted = Dict{String,Dict{Module,Int}}()
    for m in all, name in names(m; all=true, imported=true)
        isdefined(m, name) || continue
        value = getfield(m, name)
        (value isa Function || value isa Type) || continue
        for method in methods(value)
            file = string(method.file)
            inside(file) || continue
            tally = get!(counted, file, Dict{Module,Int}())
            tally[method.module] = get(tally, method.module, 0) + 1
        end
    end
    Dict(file => argmax(tally) for (file, tally) in counted)
end

leaf(node) = children(node) === nothing
name_of(node) = leaf(node) && kind(node) == K"Identifier" ? node.val : nothing

function bound!(names, node)
    if kind(node) in (K"function", K"->", K"=", K"let", K"for", K"do", K"generator")
        head = first(children(node))
        collect!(names, head)
    end
    leaf(node) || foreach(child -> bound!(names, child), children(node))
end

function collect!(names, node)
    name = name_of(node)
    name === nothing || push!(names, name)
    leaf(node) || foreach(child -> collect!(names, child), children(node))
end

"The name of `f(x) = …`, `function f(x)` or `X{T}(x) where T = …`."
function defined(node)
    kind(node) in (K"function", K"=") && !leaf(node) || return nothing
    head = first(children(node))
    while !leaf(head) && kind(head) in (K"where", K"::", K"curly", K"call")
        head = first(children(head))
    end
    kind(first(children(node))) in (K"where", K"::", K"call") ? name_of(head) : nothing
end

function functions!(names, node)
    name = defined(node)
    name === nothing || push!(names, name)
    leaf(node) || foreach(child -> functions!(names, child), children(node))
end

"The methods of a function, or of a type with that many type parameters: `X{K, V}(…)` runs other
ones than `X(…)`, and `methods(X)` gives those of `X(…)` alone."
function called(value, curly)
    value isa Type || return collect(methods(value))
    given, variables = value, TypeVar[]
    for _ in 1:curly
        given isa UnionAll || return Method[]
        variable = TypeVar(:X, given.var.lb, given.var.ub)
        push!(variables, variable)
        given = given{variable}
    end
    signature = Tuple{Type{given},Vararg{Any}}
    for variable in reverse(variables)
        signature = UnionAll(variable, signature)
    end
    found = Base._methods_by_ftype(signature, -1, Base.get_world_counter())
    # Methods of every type, such as `(::Type{T})(x) where T`, are none of this one.
    own = Base.unwrap_unionall(value).name
    ours(method) = begin
        first = Base.unwrap_unionall(Base.unwrap_unionall(method.sig).parameters[1])
        first isa DataType && first <: Type || return false
        made = Base.unwrap_unionall(first.parameters[1])
        made isa DataType && made.name === own
    end
    Method[match.method for match in found if ours(match.method)]
end

"Types without a constructor of their own: Julia puts the one it makes on the first field."
function made!(found, node, path, lines)
    if kind(node) == K"struct"
        head, body = children(node)[end-1:end]
        while !leaf(head)
            head = first(children(head))
        end
        own = Set{Symbol}()
        functions!(own, body)
        if name_of(head) !== nothing && !(name_of(head) in own)
            range = JuliaSyntax.byte_range(node)
            found[(path, name_of(head))] = (lines(first(range)), lines(last(range)))
        end
    end
    leaf(node) || foreach(child -> made!(found, child, path, lines), children(node))
end

const MADE = Dict{Tuple{String,Symbol},Tuple{Int,Int}}()
const ROWS = Set{String}()

function row(path, line, file, target, name)
    first, last = get(MADE, (file, name), (0, -1))
    target = first <= target <= last ? first : target
    push!(ROWS, join(("call", place(path), line, place(file), target, target, name), "\t"))
end

function visit(node, path, lines, m, locals)
    if kind(node) == K"macrocall"
        name = first(children(node))
        lstrip(JuliaSyntax.sourcetext(name), '@') == "deprecate" && return
    end
    if kind(node) in (K"function", K"macro") || kind(node) == K"=" && kind(first(children(node))) in (K"call", K"where", K"::")
        inner = Set{Symbol}()
        head = first(children(node))
        while !leaf(head) && kind(head) in (K"where", K"::")
            head = first(children(head))
        end
        leaf(head) || foreach(child -> collect!(inner, child), children(head)[2:end])
        length(children(node)) > 1 && bound!(inner, children(node)[2])
        for child in children(node)[2:end]
            visit(child, path, lines, m, union(locals, inner))
        end
        return
    end
    if kind(node) == K"call"
        parts = children(node)
        infix = JuliaSyntax.is_infix_op_call(node)
        callee = infix ? parts[2] : parts[1]
        curly = !leaf(callee) && kind(callee) == K"curly" ? length(children(callee)) - 1 : 0
        while !leaf(callee) && kind(callee) == K"curly"
            callee = first(children(callee))
        end
        target, name = m, name_of(callee)
        if name === nothing && kind(callee) == K"."
            owner, member = children(callee)
            member = kind(member) == K"quote" ? first(children(member)) : member
            owner = name_of(owner)
            if owner !== nothing && !(owner in locals) && isdefined(m, owner) && getfield(m, owner) isa Module
                target, name = getfield(m, owner), name_of(member)
            end
        elseif name in locals
            name = nothing
        end
        if name !== nothing && isdefined(target, name)
            value = getfield(target, name)
            arguments = filter(part -> part !== callee && kind(part) != K"parameters" && kind(part) != K"=", parts[1:end])
            infix || (arguments = filter(part -> kind(part) != K"parameters" && kind(part) != K"=", parts[2:end]))
            splat = any(part -> kind(part) == K"...", arguments)
            count = length(arguments)
            # `length(queue)` extends a function of Base: which method runs is open.
            if (value isa Function || value isa Type) && Base.moduleroot(parentmodule(value)) === PACKAGE
                for method in called(value, curly)
                    file = string(method.file)
                    inside(file) && isfile(file) || continue
                    takes = method.nargs - 1
                    (splat || (method.isva ? count >= takes - 1 : count == takes)) || continue
                    line = lines(first(JuliaSyntax.byte_range(callee)))
                    row(path, line, file, method.line, nameof(value))
                end
            end
        end
    end
    leaf(node) || foreach(child -> visit(child, path, lines, m, locals), children(node))
end

let all = modules(Module[], PACKAGE), owned = owners(all), trees = []
    for (folder, _, files) in walkdir(ROOT), file in files
        endswith(file, ".jl") || continue
        path = joinpath(folder, file)
        test = occursin("/test/", path) || occursin("/benchmark/", path)
        m = get(owned, path, test ? PACKAGE : nothing)
        m === nothing && continue
        text = read(path, String)
        source = JuliaSyntax.SourceFile(text)
        tree = try
            JuliaSyntax.parseall(SyntaxNode, text; ignore_warnings=true)
        catch
            continue
        end
        lines = byte -> JuliaSyntax.source_line(source, byte)
        made!(MADE, tree, path, lines)
        push!(trees, (tree, path, lines, m, test))
    end
    for (tree, path, lines, m, test) in trees
        # The package does not know what a test file defines.
        own = Set{Symbol}()
        test && functions!(own, tree)
        visit(tree, path, lines, m, own)
    end
end
write(ARGS[3], join(sort!(collect(ROWS)), "\n") * "\n")
write(ARGS[4], "")
