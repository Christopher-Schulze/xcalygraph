<?php
/**
 * References of Blade views and of the PHP code that renders them, by the rules of Laravel.
 *
 * Usage: php blade-uses.php AUTOLOAD ROOT PREFIX [VIEWS_DIR]
 *   AUTOLOAD is the vendor/autoload.php of a folder with `nikic/php-parser` (composer require
 *   nikic/php-parser illuminate/view illuminate/database illuminate/pagination). Sources of ROOT are parsed, never run. VIEWS_DIR defaults to
 *   resources/views. Writes
 *   PREFIX.uses.tsv     form source line holder holder_line target first last name (score-templates.py)
 *   PREFIX.other.tsv    form source line holder state text: external, unknown, dynamic, ambiguous
 *   PREFIX.decls.tsv    kind file line end name
 *   PREFIX.context.tsv  view variable form source line used_at: which variable reaches which view
 *   PREFIX.check.tsv    form file own compiler: counts against Laravel's own BladeCompiler, differences only
 */

use PhpParser\Node;
use PhpParser\Node\Expr;
use PhpParser\Node\Scalar\String_;
use PhpParser\NodeFinder;
use PhpParser\NodeTraverser;
use PhpParser\NodeVisitor\NameResolver;
use PhpParser\ParserFactory;

[, $autoload, $root, $prefix] = $argv;
require $autoload;
ini_set('memory_limit', '1G');
$root = realpath($root);
$views = trim($argv[4] ?? 'resources/views', '/');
$parser = (new ParserFactory())->createForNewestSupportedVersion();
$finder = new NodeFinder();
$uses = $other = $decls = $context = $check = [];

function files(string $root, string $suffix): array
{
    $skip = ['vendor', 'node_modules', '.git', 'storage'];
    $walk = new RecursiveIteratorIterator(new RecursiveCallbackFilterIterator(
        new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS),
        fn ($entry, $key, $it) => !($it->hasChildren() && in_array($entry->getFilename(), $skip)
            && !str_contains($entry->getPathname(), '/views/'))
    ));
    $found = [];
    foreach ($walk as $entry) {
        if ($entry->isFile() && str_ends_with($entry->getFilename(), $suffix)) {
            $found[] = substr($entry->getPathname(), strlen($root) + 1);
        }
    }
    sort($found);
    return $found;
}

function parse(string $code): array
{
    global $parser;
    $tree = $parser->parse($code) ?? [];
    $walk = new NodeTraverser();
    $walk->addVisitor(new NameResolver());
    return $walk->traverse($tree);
}

function studly(string $word): string
{
    return str_replace(' ', '', ucwords(str_replace(['-', '_'], ' ', $word)));
}

function kebab(string $word): string
{
    return strtolower(preg_replace('/(?<!^)([A-Z])/', '-$1', $word));
}

// ---- 1. PHP declarations -------------------------------------------------------------------
$views_index = [];
foreach (files($root, '.blade.php') as $file) {
    if (str_starts_with($file, "$views/")) {
        $name = str_replace('/', '.', substr($file, strlen($views) + 1, -10));
        $views_index[$name] = $file;
    }
}
$php = array_values(array_filter(files($root, '.php'), fn ($file) => !str_ends_with($file, '.blade.php')));
$trees = $classes = $functions = $routes = $directives = $aliases = $wires = $config = $methods = $constants = [];
$parents = $types = $traits = $constructed = [];
// Methods that a value of the framework answers too: such a name alone names no class of the project.
$foreign = [];
foreach (['Support\\Collection', 'Support\\MessageBag', 'Support\\ViewErrorBag', 'Support\\Stringable', 'Support\\Carbon', 'Support\\HtmlString',
    'Database\\Eloquent\\Collection', 'Database\\Eloquent\\Model', 'Database\\Eloquent\\Builder', 'Database\\Query\\Builder',
    'Pagination\\LengthAwarePaginator', 'View\\View', 'View\\Factory', 'View\\ComponentAttributeBag', 'View\\ComponentSlot'] as $class) {
    if (class_exists("Illuminate\\$class")) {
        $foreign += array_flip(array_map('strtolower', get_class_methods("Illuminate\\$class")));
    }
}
foreach ($php as $file) {
    try {
        $trees[$file] = parse(file_get_contents("$root/$file"));
    } catch (PhpParser\Error $error) {
        fwrite(STDERR, "unparsed $file: {$error->getMessage()}\n");
        continue;
    }
    foreach ($finder->findInstanceOf($trees[$file], Node\Stmt\ClassLike::class) as $class) {
        if ($class->name === null) {
            continue;
        }
        $full = $class->namespacedName->toString();
        $classes[$full] = [$file, $class->name->getStartLine(), $class->getEndLine(), $class->name->toString()];
        $parents[$full] = $class instanceof Node\Stmt\Class_ && $class->extends ? $class->extends->toString() : null;
        foreach ($class->getTraitUses() as $use) {
            foreach ($use->traits as $trait) {
                $traits[$full][] = $trait->toString();
            }
        }
        foreach ($class->getMethods() as $method) {
            if ($method->name->toString() === '__construct') {
                foreach ($method->params as $param) {
                    if ($param->type instanceof Node\Name && $param->var instanceof Expr\Variable) {
                        $constructed[$full][$param->var->name] = $param->type->toString();
                    }
                }
            }
            $methods[$method->name->toString()][$full] = [$file, $method->name->getStartLine(), $method->getEndLine()];
        }
        foreach ($class->stmts as $member) {
            if ($member instanceof Node\Stmt\EnumCase) {
                $constants[$full][$member->name->toString()] = [$file, $member->getStartLine(), $member->getEndLine()];
            }
            foreach ($member instanceof Node\Stmt\ClassConst ? $member->consts : [] as $const) {
                $constants[$full][$const->name->toString()] = [$file, $const->getStartLine(), $const->getEndLine()];
            }
        }
    }
    foreach ($finder->findInstanceOf($trees[$file], Node\Stmt\Function_::class) as $function) {
        $functions[strtolower($function->namespacedName->toString())] =
            [$file, $function->name->getStartLine(), $function->getEndLine(), $function->name->toString()];
    }
    foreach ($finder->findInstanceOf($trees[$file], Expr\StaticCall::class) as $call) {
        $class = $call->class instanceof Node\Name ? $call->class->getLast() : '';
        $method = $call->name instanceof Node\Identifier ? $call->name->toString() : '';
        $first = literal($call->args[0] ?? null);
        $at = [$file, $call->getStartLine(), $call->getEndLine()];
        if ($class === 'Blade' && in_array($method, ['directive', 'if']) && $first !== null) {
            $directives[$first] = [...$at, $first];
            if ($method === 'if') {
                foreach (['else', 'end', 'unless'] as $form) {
                    $directives[$form . $first] = [...$at, $first];
                }
            }
        }
        if ($class === 'Blade' && $method === 'component' && $first !== null) {
            $second = $call->args[1]->value ?? null;
            $aliases[$first] = $second instanceof Expr\ClassConstFetch ? $second->class->toString() : $first;
        }
        if ($class === 'Livewire' && $method === 'component' && $first !== null) {
            $second = $call->args[1]->value ?? null;
            $wires[$first] = $second instanceof Expr\ClassConstFetch ? $second->class->toString() : null;
        }
    }
}

function literal($argument): ?string
{
    $value = $argument instanceof Node\Arg ? $argument->value : $argument;
    return $value instanceof String_ ? $value->value : null;
}

/** Literal alternatives of an expression, or null if a part is only known at run time. */
function literals(?Node $value): array
{
    if ($value instanceof String_) {
        return [$value];
    }
    if ($value instanceof Expr\Ternary) {
        return [...($value->if ? literals($value->if) : []), ...literals($value->else)];
    }
    if ($value instanceof Expr\Match_) {
        return array_merge(...array_map(fn ($arm) => literals($arm->body), $value->arms));
    }
    if ($value instanceof Expr\Array_) {
        return array_merge([], ...array_map(fn ($item) => literals($item->value), $value->items));
    }
    return [];
}

/** Named routes with the prefixes of the groups around them. */
function route_names(array $nodes, string $file, string $before): void
{
    global $routes, $finder;
    foreach ($nodes as $node) {
        if (!$node instanceof Node) {
            continue;
        }
        if ($node instanceof Expr\MethodCall || $node instanceof Expr\StaticCall) {
            $chain = [];
            for ($link = $node; $link instanceof Expr\MethodCall; $link = $link->var) {
                $chain[] = $link;
            }
            if ($link instanceof Expr\StaticCall && $link->class instanceof Node\Name && $link->class->getLast() === 'Route') {
                $chain[] = $link;
                $names = $group = $resource = null;
                foreach ($chain as $link) {
                    $called = $link->name instanceof Node\Identifier ? $link->name->toString() : '';
                    if (in_array($called, ['name', 'as']) && literal($link->args[0] ?? null) !== null) {
                        $names = [literal($link->args[0]), $link->args[0]->getStartLine()];
                    }
                    if ($called === 'group') {
                        foreach ($link->args as $argument) {
                            if ($argument->value instanceof Expr\Closure || $argument->value instanceof Expr\ArrowFunction) {
                                $group = $argument->value;
                            }
                            if ($argument->value instanceof Expr\Array_) {
                                foreach ($argument->value->items as $item) {
                                    if (literal($item->key) === 'as' && literal($item->value) !== null) {
                                        $names = [literal($item->value), $item->getStartLine()];
                                    }
                                }
                            }
                        }
                    }
                    if (in_array($called, ['resource', 'apiResource', 'singleton']) && literal($link->args[0] ?? null)) {
                        $resource = [str_replace('/', '.', literal($link->args[0])), $link->getStartLine()];
                    }
                }
                if ($group) {
                    route_names($group->getStmts() ?? [], $file, $before . ($names[0] ?? ''));
                } elseif ($resource) {
                    foreach (['index', 'create', 'store', 'show', 'edit', 'update', 'destroy'] as $action) {
                        $routes["$before{$resource[0]}.$action"] = [$file, $resource[1], $resource[1]];
                    }
                } elseif ($names) {
                    $routes[$before . $names[0]] = [$file, $names[1], $names[1]];
                }
                continue;
            }
        }
        foreach ($node->getSubNodeNames() as $part) {
            $child = $node->$part;
            route_names(is_array($child) ? $child : [$child], $file, $before);
        }
    }
}
foreach ($trees as $file => $tree) {
    if (str_starts_with($file, 'routes/')) {
        route_names($tree, $file, '');
    }
}

/** Dotted keys of the array that a config or language file returns. */
function array_keys_of(array $tree, string $file, string $name): array
{
    $found = [$name => [$file, 1, 1]];
    $walk = function (Expr\Array_ $array, string $before) use (&$walk, &$found, $file) {
        foreach ($array->items as $item) {
            $key = $item ? literal($item->key) : null;
            if ($key !== null) {
                $found["$before.$key"] = [$file, $item->getStartLine(), $item->getEndLine()];
                if ($item->value instanceof Expr\Array_) {
                    $walk($item->value, "$before.$key");
                }
            }
        }
    };
    foreach ($tree as $statement) {
        if ($statement instanceof Node\Stmt\Return_ && $statement->expr instanceof Expr\Array_) {
            $walk($statement->expr, $name);
        }
    }
    return $found;
}
$language = [];
foreach ($trees as $file => $tree) {
    if (preg_match('~^config/([\w-]+)\.php$~', $file, $part)) {
        $config += array_keys_of($tree, $file, $part[1]);
    }
    if (preg_match('~^(?:resources/)?lang/en/(.+)\.php$~', $file, $part)) {
        $language += array_keys_of($tree, $file, $part[1]);
    }
}

// ---- 2. The rules by which a name means a declaration ---------------------------------------
function view_file(string $name): ?string
{
    global $views_index;
    if (str_contains($name, '::')) {
        [$space, $rest] = explode('::', $name, 2);
        foreach (["vendor.$space.$rest", "vendor.$space.html.$rest"] as $published) {
            if (isset($views_index[$published])) {
                return $views_index[$published];
            }
        }
        return null;
    }
    return $views_index[str_replace('/', '.', $name)] ?? null;
}

/** ComponentTagCompiler::componentClass: alias, class, class in a folder of its name, anonymous view. */
function component(string $name): ?array
{
    global $classes, $aliases;
    if (isset($aliases[$name])) {
        $target = $aliases[$name];
        return isset($classes[$target]) ? $classes[$target] : (view_file($target) ? [view_file($target), 1, 1, view_file($target)] : null);
    }
    if (str_contains($name, '::')) {
        $file = view_file(str_replace('::', '::components.', $name)) ?? view_file($name);
        return $file ? [$file, 1, 1, $file] : null;
    }
    $parts = array_map('studly', explode('.', $name));
    $guess = 'App\\View\\Components\\' . implode('\\', $parts);
    foreach ([$guess, $guess . '\\' . end($parts)] as $class) {
        if (isset($classes[$class])) {
            return $classes[$class];
        }
    }
    $last = preg_replace('/^.*\./', '', $name);
    foreach (["components.$name", "components.$name.index", "components.$name.$last"] as $view) {
        if ($file = view_file($view)) {
            return [$file, 1, 1, $file];
        }
    }
    return null;
}

function livewire(string $name): ?array
{
    global $classes, $wires;
    if (isset($wires[$name])) {
        return $classes[$wires[$name]] ?? null;
    }
    $parts = implode('\\', array_map('studly', explode('.', $name)));
    return $classes["App\\Livewire\\$parts"] ?? $classes["App\\Http\\Livewire\\$parts"] ?? null;
}

function method_of(string $class, string $method): ?array
{
    global $methods, $parents, $traits;
    for ($depth = 0; $class && $depth < 9; $depth++, $class = $parents[$class] ?? null) {
        if (isset($methods[$method][$class])) {
            return $methods[$method][$class];
        }
        foreach ($traits[$class] ?? [] as $trait) {
            if ($found = method_of($trait, $method)) {
                return $found;
            }
        }
    }
    return null;
}

function add(string $form, string $source, int $line, array $holder, ?array $target, string $text, string $state = 'unknown'): void
{
    global $uses, $other;
    if ($target) {
        $uses[] = [$form, $source, $line, ...$holder, $target[0], $target[1], $target[2], $target[3] ?? $text];
    } else {
        $other[] = [$form, $source, $line, $holder[0], $state, preg_replace('/\s+/', ' ', substr($text, 0, 120))];
    }
}

function view_target(string $name): ?array
{
    $file = view_file($name);
    return $file ? [$file, 1, 1, $file] : null;
}

/** Expressions behind the keys that an expression hands over. */
function data_values(?Node $value): array
{
    $found = [];
    if ($value instanceof Expr\Array_) {
        foreach ($value->items as $item) {
            if ($item && literal($item->key) !== null) {
                $found[literal($item->key)] = $item->value;
            }
        }
    } elseif ($value instanceof Expr\FuncCall && $value->name instanceof Node\Name) {
        foreach ($value->args as $argument) {
            if ($value->name->getLast() === 'compact' && literal($argument) !== null) {
                $found[literal($argument)] = new Expr\Variable(literal($argument));
            } elseif ($value->name->getLast() === 'array_merge') {
                $found += data_values($argument->value);
            }
        }
    } elseif ($value instanceof Expr\BinaryOp\Plus) {
        $found = data_values($value->left) + data_values($value->right);
    }
    return $found;
}

/** Keys that an expression hands over: array literals, compact(), array_merge(), `+`. */
function data_keys(?Node $value): array
{
    if ($value instanceof Expr\Array_) {
        $keys = [];
        foreach ($value->items as $item) {
            if ($item && literal($item->key) !== null) {
                $keys[literal($item->key)] = $item->getStartLine();
            }
        }
        return $keys;
    }
    if ($value instanceof Expr\FuncCall && $value->name instanceof Node\Name) {
        $keys = [];
        foreach ($value->args as $argument) {
            if ($value->name->getLast() === 'compact' && literal($argument) !== null) {
                $keys[literal($argument)] = $argument->getStartLine();
            } elseif ($value->name->getLast() === 'array_merge') {
                $keys += data_keys($argument->value);
            }
        }
        return $keys;
    }
    if ($value instanceof Expr\BinaryOp\Plus) {
        return data_keys($value->left) + data_keys($value->right);
    }
    return [];
}

/** Views that PHP code renders: `view()`, `View::make`, `->view()`, `Route::view`, mail contents. */
function renders(array $tree, string $file, ?array $fixed = null): void
{
    global $finder, $context, $types;
    $owners = [];
    if (!$fixed) {
        foreach ($finder->find($tree, fn ($node) => $node instanceof Node\Stmt\ClassMethod || $node instanceof Node\Stmt\Function_) as $owner) {
            $typed = [];
            foreach ($owner->params as $param) {
                if ($param->type instanceof Node\Name && $param->var instanceof Expr\Variable) {
                    $typed[$param->var->name] = $param->type->toString();
                }
            }
            foreach ($finder->findInstanceOf($owner, Expr\Assign::class) as $assign) {
                if ($assign->var instanceof Expr\Variable && is_string($assign->var->name) && $assign->expr instanceof Expr\New_
                    && $assign->expr->class instanceof Node\Name) {
                    $typed[$assign->var->name] = $assign->expr->class->toString();
                }
            }
            $owners[] = [$owner->name->toString(), $owner->name->getStartLine(), $owner->getEndLine(), $typed];
        }
    }
    $with = [];
    foreach ($finder->findInstanceOf($tree, Expr\MethodCall::class) as $call) {
        if ($call->name instanceof Node\Identifier && $call->name->toString() === 'with') {
            $keys = literal($call->args[0] ?? null) !== null
                ? [literal($call->args[0]) => $call->args[0]->getStartLine()] : data_keys($call->args[0]->value ?? null);
            for ($link = $call->var; $link instanceof Expr\MethodCall; $link = $link->var) {
                $with[spl_object_id($link)] = ($with[spl_object_id($link)] ?? []) + $keys;
            }
            $with[spl_object_id($link)] = ($with[spl_object_id($link)] ?? []) + $keys;
        }
    }
    $calls = $finder->find($tree, fn ($node) => $node instanceof Expr\FuncCall || $node instanceof Expr\StaticCall
        || $node instanceof Expr\MethodCall || $node instanceof Expr\New_);
    foreach ($calls as $call) {
        $named = $call instanceof Expr\New_ ? $call->class : $call->name;
        $name = $named instanceof Node\Identifier ? $named->toString() : ($named instanceof Node\Name ? $named->getLast() : '');
        $class = $call instanceof Expr\StaticCall && $call->class instanceof Node\Name ? $call->class->getLast() : '';
        $sites = [];
        $arguments = array_values(array_filter($call->args ?? [], fn ($argument) => $argument instanceof Node\Arg));
        $at = fn (int $index) => $arguments[$index]->value ?? null;
        if ($call instanceof Expr\FuncCall && $name === 'view') {
            $sites[] = [$at(0), $at(1)];
        } elseif ($class === 'View' && in_array($name, ['make', 'first', 'composer', 'creator'])) {
            $sites[] = [$at(0), $at(1)];
        } elseif ($class === 'Route' && $name === 'view') {
            $sites[] = [$at(1), $at(2)];
        } elseif ($call instanceof Expr\MethodCall && in_array($name, ['view', 'markdown', 'make', 'first', 'text', 'layout'])
            && !($call->var instanceof Expr\Variable && $call->var->name === 'this')) {
            // Only a name that is a view counts: `text('..')` of a mail message is not one.
            $sites[] = [$at(0), $at(1), $name === 'view' || $name === 'markdown'];
        } elseif ($call instanceof Expr\New_ && $name === 'Content') {
            $data = null;
            foreach ($arguments as $argument) {
                $data = $argument->name?->toString() === 'with' ? $argument->value : $data;
            }
            foreach ($arguments as $argument) {
                if (in_array($argument->name?->toString(), ['view', 'markdown', 'text', 'html'])) {
                    $sites[] = [$argument->value, $data];
                }
            }
        }
        foreach ($sites as $site) {
            if ($site[0] === null) {
                continue;
            }
            $line = $site[0]->getStartLine();
            $holder = $fixed ?? ['', 0];
            $typed = [];
            foreach ($owners as $owner) {
                if ($owner[1] <= $line && $line <= $owner[2]) {
                    $typed = $owner[3];
                    $holder = [$owner[0], $owner[1]];
                }
            }
            $found = literals($site[0]);
            $keys = data_keys($site[1]) + ($with[spl_object_id($call)] ?? []);
            foreach ($found as $value) {
                $target = view_target($value->value);
                if ($target || ($site[2] ?? true)) {
                    add('render', $file, $value->getStartLine(), $holder, $target, $value->value);
                }
                foreach ($target ? $keys : [] as $key => $key_line) {
                    $context[] = [$target[0], $key, 'render', $file, $key_line];
                }
                foreach ($target ? data_values($site[1]) : [] as $key => $expression) {
                    $class = $expression instanceof Expr\Variable && is_string($expression->name) ? $typed[$expression->name] ?? null
                        : ($expression instanceof Expr\New_ && $expression->class instanceof Node\Name ? $expression->class->toString() : null);
                    if ($class) {
                        $types[$target[0]][$key][$class] = true;
                    }
                }
            }
            if (!$found && ($site[2] ?? true)) {
                $code = (new PhpParser\PrettyPrinter\Standard())->prettyPrintExpr($site[0]);
                add('render', $file, $line, $holder, null, $code, 'dynamic');
            }
        }
    }
}
foreach ($trees as $file => $tree) {
    renders($tree, $file);
    // A Livewire component without render() shows the view of its name.
    foreach ($classes as $full => [$home, $line, , $short]) {
        if ($home === $file && preg_match('/^App\\\\(?:Http\\\\)?Livewire\\\\(.+)$/', $full, $part)
            && !isset($methods['render'][$full])) {
            $view = 'livewire.' . implode('.', array_map('kebab', explode('\\', $part[1])));
            if ($target = view_target($view)) {
                add('render', $file, $line, [$short, $line], $target, $view);
            }
        }
    }
}

// ---- 3. Blade views ------------------------------------------------------------------------
const VIEW_AT = ['extends' => 0, 'include' => 0, 'includeIf' => 0, 'includeWhen' => 1, 'includeUnless' => 1,
    'includeFirst' => 0, 'component' => 0, 'componentFirst' => 0, 'each' => 0, 'extendsFirst' => 0, 'includeIsolated' => 0];
const BUILTIN = 'if elseif else endif unless endunless isset endisset empty endempty auth endauth guest endguest elseguest elseauth can cannot canany elsecan
    elsecanany elsecannot endcan endcannot endcanany foreach endforeach forelse endforelse for endfor while endwhile switch case default endswitch break continue
    php endphp verbatim endverbatim section endsection stop show append overwrite yield parent stack push endpush pushOnce endPushOnce pushIf elsePushIf endPushIf prepend endprepend
    slot endslot component endcomponent componentfirst endcomponentfirst props aware csrf method error enderror json js class style checked selected disabled readonly
    required lang endlang choice env endenv production endproduction dd dump inject once endonce use vite viteReactRefresh livewire livewireStyles livewireScripts script endscript
    assets endassets persist endpersist teleport endteleport entangle this session endsession hasSection sectionMissing hasStack fragment endfragment context endcontext
    prependOnce endPrependOnce unset bool includeFirst endcomponentFirst';
$builtin = array_flip(preg_split('/\s+/', BUILTIN));

function blank(string $text): string
{
    return preg_replace('/[^\r\n]/', ' ', $text);
}

/** End of the balanced parentheses that open at $open, by PHP's own tokens. */
function closing(string $text, int $open): ?int
{
    $depth = 0;
    $at = $open - 6;
    foreach (token_get_all('<?php ' . substr($text, $open)) as $token) {
        $piece = is_array($token) ? $token[1] : $token;
        if ($token === '(') {
            $depth++;
        } elseif ($token === ')' && --$depth === 0) {
            return $at;
        }
        $at += strlen($piece);
    }
    return null;
}

final class View
{
    public array $directives = [], $tags = [], $code = [], $extends = [], $yields = [], $sections = [], $stacks = [], $pushes = [], $components = [];
    public string $text = '';
}

function read_view(string $file): View
{
    global $root;
    $view = new View();
    $text = file_get_contents("$root/$file");
    // The order of BladeCompiler::compileString.
    $text = preg_replace_callback('/(?<!@)@verbatim(\s*)(.*?)@endverbatim/s', fn ($m) => blank($m[0]), $text);
    $line = fn (int $offset) => substr_count($text, "\n", 0, $offset) + 1;
    $text = preg_replace_callback('/(?<!@)@php(.*?)@endphp/s', function ($m) use ($view, &$text) {
        // `@php(...)` is a statement, its closing word belongs to another block.
        $view->code[] = [$m[1][0], $m[1][1], true];
        return blank($m[0][0]);
    }, $text, -1, $count, PREG_OFFSET_CAPTURE);
    $text = preg_replace_callback('/\{\{--(.*?)--\}\}/s', fn ($m) => blank($m[0]), $text);
    $text = preg_replace_callback('/<\?(?:php|=)(.*?)(?:\?>|\z)/s', function ($m) use ($view) {
        $view->code[] = [$m[1][0], $m[1][1], true];
        return blank($m[0][0]);
    }, $text, -1, $count, PREG_OFFSET_CAPTURE);
    foreach ($view->code as &$code) {
        $code[1] = $line($code[1]);
    }
    unset($code);
    // Component tags: name and attributes with quotes, `{{ }}` and `@class(..)` inside.
    $value = '(?:"[^"]*"|\'[^\']*\'|[^\'"=<>\s]+)';
    preg_match_all('~<\s*(x[-:]|livewire:)([\w\-:.]*)((?:\s+(?:@(?:class|style)\s*\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*\)|\{\{.*?\}\}|[\w\-:.@%$]+(?:\s*=\s*' . $value . ')?))*)\s*/?>~s',
        $text, $tags, PREG_SET_ORDER | PREG_OFFSET_CAPTURE);
    foreach ($tags as $tag) {
        $attributes = [];
        preg_match_all('~(?<![\w\-:.@$])([\w\-:.@$]+)(?:\s*=\s*(' . $value . '))?~s', $tag[3][0], $pairs, PREG_SET_ORDER | PREG_OFFSET_CAPTURE);
        foreach ($pairs as $pair) {
            $at = $line($tag[3][1] + $pair[0][1]);
            $written = isset($pair[2]) ? trim($pair[2][0], '"\'') : '';
            $attributes[$pair[1][0]] = [$written, $at];
            if (preg_match('/^:(?!:)/', $pair[1][0])) {
                $view->code[] = [str_starts_with($pair[1][0], ':$') ? substr($pair[1][0], 1) : $written, $at, false];
            }
        }
        $view->tags[] = [$tag[1][0], $tag[2][0], $line($tag[0][1]), $attributes];
    }
    // Directives with balanced arguments.
    $offset = 0;
    while (preg_match('/\B@(@?\w+(?:::\w+)?)([ \t]*)(\()?/', $text, $m, PREG_OFFSET_CAPTURE, $offset)) {
        $offset = $m[0][1] + strlen($m[0][0]);
        $name = $m[1][0];
        if ($name[0] === '@') {
            continue;
        }
        $arguments = null;
        if (isset($m[3])) {
            $end = closing($text, $m[3][1]);
            if ($end !== null) {
                $arguments = substr($text, $m[3][1] + 1, $end - $m[3][1] - 1);
            }
        }
        $view->directives[] = [$name, $arguments, $line($m[0][1]), $m[0][1]];
        if ($arguments !== null) {
            $loop = in_array($name, ['foreach', 'forelse']);
            $view->code[] = [$loop ? "foreach($arguments){}" : $arguments, $line($m[3][1]), $loop || $name === 'php'];
        }
    }
    preg_match_all('/(?<!@)(?:\{!!\s*(.+?)\s*!!\}|\{\{\{?\s*(.+?)\s*\}?\}\})/s', $text, $echoes, PREG_SET_ORDER | PREG_OFFSET_CAPTURE);
    foreach ($echoes as $echo) {
        $part = isset($echo[2]) ? $echo[2] : $echo[1];
        $view->code[] = [$part[0], $line($part[1]), false];
    }
    $view->text = $text;
    return $view;
}

$read = $passes = $calls = [];
$blade = array_values(array_filter(files($root, '.blade.php'), fn ($file) => true));
foreach ($blade as $file) {
    $view = $read[$file] = read_view($file);
    $lines = substr_count($view->text, "\n") + 1;
    $open = [];
    $holders = [];
    foreach ($view->directives as [$name, $arguments, $line]) {
        $tree = null;
        if ($arguments !== null) {
            try {
                $tree = parse("<?php f($arguments\n);")[0]->expr->args;
            } catch (PhpParser\Error) {
            }
        }
        $first = literal($tree[0] ?? null);
        if (in_array($name, ['section', 'push', 'prepend', 'pushOnce', 'prependOnce', 'slot'])) {
            $kind = $name === 'section' ? 'section' : ($name === 'slot' ? 'slot' : 'push');
            $entry = [$kind, $file, $line, $line, $first ?? '?'];
            if ($first !== null && $kind === 'section') {
                $view->sections[$first] = $line;
            } elseif ($first !== null && $kind === 'push') {
                $view->pushes[$first] = $line;
            }
            if (count($tree ?? []) > 1) {
                $holders[] = $entry;
            } else {
                $open[] = $entry;
            }
        } elseif (in_array($name, ['endsection', 'stop', 'show', 'append', 'overwrite', 'endpush', 'endprepend', 'endPushOnce', 'endPrependOnce', 'endslot']) && $open) {
            $entry = array_pop($open);
            $entry[3] = $line;
            $holders[] = $entry;
            if ($name === 'show' && $entry[0] === 'section') {
                $view->yields[$entry[4]] ??= [$file, $entry[2], $entry[2], $entry[4]];
            }
        } elseif ($name === 'yield' && $first !== null) {
            $view->yields[$first] ??= [$file, $line, $line, $first];
            $decls[] = ['yield', $file, $line, $line, $first];
        } elseif ($name === 'stack' && $first !== null) {
            $view->stacks[$first] ??= [$file, $line, $line, $first];
            $decls[] = ['stack', $file, $line, $line, $first];
        } elseif (in_array($name, ['props', 'aware']) && ($tree[0]->value ?? null) instanceof Expr\Array_) {
            foreach ($tree[0]->value->items as $item) {
                $prop = literal($item->key) ?? literal($item->value);
                $decls[] = ['prop', $file, $line + $item->getStartLine() - 1, $line + $item->getStartLine() - 1, $prop ?? '?'];
            }
        }
    }
    array_push($holders, ...$open);
    array_push($decls, ...$holders);
    usort($holders, fn ($a, $b) => $a[2] <=> $b[2]);
    $holder = function (int $line) use ($holders): array {
        $found = ['', 0];
        foreach ($holders as $entry) {
            if ($entry[2] <= $line && $line <= $entry[3]) {
                $found = [$entry[4], $entry[2]];
            }
        }
        return $found;
    };
    foreach ($view->directives as [$name, $arguments, $line]) {
        if (isset($directives[$name])) {
            add('directive', $file, $line, $holder($line), $directives[$name], $name);
            if (!isset(VIEW_AT[$name])) {
                continue;
            }
        }
        if (!isset($builtin[$name]) && !isset(VIEW_AT[$name])) {
            add('directive', $file, $line, $holder($line), null, "@$name", $arguments === null ? 'no directive' : 'unknown');
        }
        if ($arguments === null) {
            continue;
        }
        try {
            $tree = parse("<?php f($arguments\n);")[0]->expr->args;
        } catch (PhpParser\Error) {
            continue;
        }
        if (isset(VIEW_AT[$name])) {
            $value = $tree[VIEW_AT[$name]]->value ?? null;
            $found = literals($value);
            foreach ($found as $literal) {
                $target = view_target($literal->value);
                $at = $line + $literal->getStartLine() - 1;
                $form = $name === 'extends' ? 'extends' : ($name === 'component' ? '@component' : 'include');
                add($form, $file, $at, $holder($at), $target, $literal->value);
                if ($target && $name === 'extends') {
                    $view->extends[] = $target[0];
                }
                if ($target) {
                    $view->components[$target[0]] = true;
                }
                $data = $tree[VIEW_AT[$name] + 1]->value ?? null;
                $keys = $name === 'each' ? array_filter([literal($tree[2] ?? null) => 1]) : data_keys($data);
                foreach ($target ? $keys : [] as $key => $key_line) {
                    $context[] = [$target[0], $key, $form, $file, $line + $key_line - 1];
                }
                foreach ($target && $name !== 'each' ? data_values($data) : [] as $key => $expression) {
                    if ($expression instanceof Expr\Variable && is_string($expression->name)) {
                        $passes[] = [$file, $expression->name, $target[0], $key];
                    }
                }
                if ($target && str_starts_with($name, 'include')) {
                    $passes[] = [$file, '*', $target[0], '*'];
                }
            }
            if ($name === 'each' && ($empty = literal($tree[3] ?? null)) && !str_starts_with($empty, 'raw|')) {
                add('include', $file, $line, $holder($line), view_target($empty), $empty);
            }
            if (!$found) {
                add($name, $file, $line, $holder($line), null, $arguments, 'dynamic');
            }
        }
        if ($name === 'livewire' && literal($tree[0] ?? null) !== null) {
            add('livewire', $file, $line, $holder($line), livewire(literal($tree[0])), literal($tree[0]));
        }
        if (in_array($name, ['inject', 'use'])) {
            $class = ltrim(literal($tree[$name === 'inject' ? 1 : 0] ?? null) ?? '', '\\');
            if ($class !== '') {
                add('php class', $file, $line, $holder($line), $classes[$class] ?? null, $class);
            }
        }
        if ($name === 'lang' && literal($tree[0] ?? null) !== null) {
            add('lang', $file, $line, $holder($line), $language[literal($tree[0])] ?? null, literal($tree[0]));
        }
    }
    foreach ($view->tags as [$kind, $name, $line, $attributes]) {
        if ($kind === 'livewire:') {
            $target = livewire($name);
            add('livewire', $file, $line, $holder($line), $target, $name);
            continue;
        }
        if ($name === 'slot' || str_starts_with($name, 'slot:') || str_starts_with($name, 'slot[')) {
            $decls[] = ['slot', $file, $line, $line, $name === 'slot' ? $attributes['name'][0] ?? '?' : substr($name, 5)];
            continue;
        }
        if ($name === 'dynamic-component') {
            add('component', $file, $line, $holder($line), null, $attributes[':component'][0] ?? $attributes['component'][0] ?? '?', 'dynamic');
            continue;
        }
        $target = component($name);
        add('component', $file, $line, $holder($line), $target, $name);
        if ($target) {
            $shown = str_ends_with($target[0], '.blade.php') ? $target[0] : null;
            foreach ($uses as $use) {
                if (!$shown && $use[0] === 'render' && $use[1] === $target[0]) {
                    $shown = $use[5];
                }
            }
            $view->components[$shown ?? $target[0]] = true;
            foreach ($constructed[array_search($target, $classes)] ?? [] as $key => $class) {
                $types[$shown ?? $target[0]][$key][$class] = true;
            }
            foreach ($attributes as $key => [$written, $at]) {
                if ($key[0] === ':' && preg_match('/^\$(\w+)$/', $key[1] === '$' ? substr($key, 1) : $written, $part)) {
                    $passes[] = [$file, $part[1], $shown ?? $target[0], lcfirst(studly(ltrim($key, ':$')))];
                }
                $context[] = [$shown ?? $target[0], lcfirst(studly(ltrim($key, ':$'))), 'component', $file, $at];
            }
        }
    }
    // Expressions.
    $imported = [];
    $trees_here = [];
    foreach ($view->code as [$code, $line, $statement]) {
        try {
            $tree = parse($statement ? "<?php $code\n;" : "<?php f($code\n);");
        } catch (PhpParser\Error) {
            $other[] = ['code', $file, $line, '', 'unparsed', preg_replace('/\s+/', ' ', substr($code, 0, 100))];
            continue;
        }
        $trees_here[] = [$tree, $line, $statement];
        foreach ($finder->findInstanceOf($tree, Node\UseItem::class) as $item) {
            $imported[$item->getAlias()->toString()] = $item->name->toString();
        }
    }
    foreach ($view->directives as [$name, $arguments]) {
        if ($name === 'use' && preg_match('/^\s*[\'"]\\\\?([\w\\\\]+)[\'"](?:\s*,\s*[\'"](\w+)[\'"])?/', $arguments ?? '', $part)) {
            $imported[$part[2] ?? preg_replace('/^.*\\\\/', '', $part[1])] = $part[1];
        }
    }
    foreach ($trees_here as [$tree, $line, $statement]) {
        foreach ($finder->find($tree, fn ($node) => $node instanceof Expr) as $node) {
            $at = $line + $node->getStartLine() - 1;
            $class = null;
            if (($node instanceof Expr\StaticCall || $node instanceof Expr\ClassConstFetch || $node instanceof Expr\New_
                || $node instanceof Expr\StaticPropertyFetch || $node instanceof Expr\Instanceof_) && $node->class instanceof Node\Name) {
                $class = ltrim($node->class->toString(), '\\');
                $class = $imported[$class] ?? $class;
                $member = $node instanceof Expr\StaticCall && $node->name instanceof Node\Identifier
                    ? method_of($class, $node->name->toString()) : null;
                if ($node instanceof Expr\ClassConstFetch && $node->name instanceof Node\Identifier) {
                    $member = $constants[$class][$node->name->toString()] ?? null;
                }
                $label = $member && $node->name instanceof Node\Identifier ? $node->name->toString() : $class;
                $target = $member ? [...$member, $label] : ($classes[$class] ?? null);
                add($member ? 'php member' : 'php class', $file, $at, $holder($at), $target, $class, 'external');
            }
            if ($node instanceof Expr\FuncCall && $node->name instanceof Node\Name) {
                $called = $node->name->getLast();
                $first = literal($node->args[0] ?? null);
                if (isset($functions[strtolower($called)])) {
                    add('php function', $file, $at, $holder($at), $functions[strtolower($called)], $called);
                }
                if ($called === 'route' || $called === 'to_route') {
                    $first !== null ? add('route', $file, $at, $holder($at), isset($routes[$first]) ? $routes[$first] : null, $first)
                        : add('route', $file, $at, $holder($at), null, 'route(..)', 'dynamic');
                } elseif ($called === 'config' && $first !== null) {
                    add('config', $file, $at, $holder($at), $config[$first] ?? null, $first);
                } elseif (in_array($called, ['__', 'trans', 'trans_choice']) && $first !== null) {
                    add('lang', $file, $at, $holder($at), $language[$first] ?? null, $first);
                }
            }
            if ($node instanceof Expr\MethodCall && $node->name instanceof Node\Identifier) {
                $called = $node->name->toString();
                $calls[] = [$file, $at, $holder($at), $node->var, $called];
            }
        }
        renders($tree, $file, ['', 0]);
    }
}

/** Whether a chain starts at a variable or a function of the project; `auth()` and `Page::query()` give values of the framework. */
function own_root(Node $receiver): bool
{
    global $functions;
    while ($receiver instanceof Expr\MethodCall || $receiver instanceof Expr\NullsafeMethodCall || $receiver instanceof Expr\PropertyFetch
        || $receiver instanceof Expr\NullsafePropertyFetch || $receiver instanceof Expr\ArrayDimFetch) {
        $receiver = $receiver->var;
    }
    return $receiver instanceof Expr\Variable
        || $receiver instanceof Expr\FuncCall && $receiver->name instanceof Node\Name && isset($functions[strtolower($receiver->name->getLast())]);
}

// Types of variables reach a view from its renderer, a class component or another view.
for ($changed = true; $changed;) {
    $changed = false;
    foreach ($passes as [$from, $variable, $to, $key]) {
        foreach ($variable === '*' ? $types[$from] ?? [] : [$key => $types[$from][$variable] ?? []] as $name => $found) {
            foreach (array_keys($found) as $class) {
                if (!isset($types[$to][$name][$class])) {
                    $types[$to][$name][$class] = $changed = true;
                }
            }
        }
    }
}
foreach ($calls as [$file, $at, $holder, $receiver, $called]) {
    $known = $receiver instanceof Expr\Variable && is_string($receiver->name) ? array_keys($types[$file][$receiver->name] ?? []) : [];
    if ($receiver instanceof Expr\FuncCall && $receiver->name instanceof Node\Name && in_array($receiver->name->getLast(), ['app', 'resolve'])
        && ($receiver->args[0]->value ?? null) instanceof Expr\ClassConstFetch) {
        $known = [ltrim($receiver->args[0]->value->class->toString(), '\\')];
    }
    if (preg_match('/^\W*(auth\(\)->user|Auth::user)\(\)$/', (new PhpParser\PrettyPrinter\Standard())->prettyPrintExpr($receiver))) {
        $known = ['App\\Models\\User'];
    }
    $places = array_values(array_unique(array_filter(array_map(fn ($class) => method_of($class, $called), $known)), SORT_REGULAR));
    $every = $methods[$called] ?? [];
    if ($places) {
        foreach ($places as $place) {
            add('typed method', $file, $at, $holder, [...$place, $called], $called);
        }
    } elseif (count($every) === 1 && !$known && !isset($foreign[strtolower($called)]) && own_root($receiver)) {
        add('unique method', $file, $at, $holder, [...reset($every), $called], $called);
    } elseif ($every) {
        add('method', $file, $at, $holder, null, $called, $known ? 'external' : 'ambiguous');
    }
}

// ---- 4. Sections fill the yield of an ancestor, pushes its stack --------------------------
$above = function (string $file) use (&$read): array {
    $chain = [];
    $todo = $read[$file]->extends;
    while ($todo) {
        $next = array_shift($todo);
        if (!isset($chain[$next]) && isset($read[$next])) {
            $chain[$next] = true;
            array_push($todo, ...$read[$next]->extends);
        }
    }
    return array_keys($chain);
};
$around = [];
foreach ($read as $file => $view) {
    foreach (array_keys($view->components) as $used) {
        $around[$used][$file] = true;
    }
}
foreach ($read as $file => $view) {
    foreach ([['section', $view->sections, 'yields'], ['push', $view->pushes, 'stacks']] as [$form, $blocks, $holes]) {
        foreach ($blocks as $name => $line) {
            if (isset($view->yields[$name]) && $view->yields[$name][1] === $line) {
                continue;
            }
            $target = null;
            foreach ($above($file) as $parent) {
                $target ??= $read[$parent]->$holes[$name] ?? null;
            }
            $state = 'no hole';
            if (!$target) {
                // The layout is a component that this view or a view around it opens.
                $seen = [];
                $todo = [$file];
                $places = [];
                while ($todo) {
                    $next = array_shift($todo);
                    if (isset($seen[$next]) || !isset($read[$next])) {
                        continue;
                    }
                    $seen[$next] = true;
                    if ($next !== $file && isset($read[$next]->$holes[$name])) {
                        $places[$next] = $read[$next]->$holes[$name];
                    }
                    array_push($todo, ...$read[$next]->extends, ...array_keys($around[$next] ?? []));
                    foreach (array_keys($read[$next]->components) as $used) {
                        if (isset($read[$used]->$holes[$name])) {
                            $places[$used] = $read[$used]->$holes[$name];
                        }
                    }
                }
                $target = count($places) === 1 ? reset($places) : null;
                $state = $places ? 'ambiguous' : $state;
            }
            add($form, $file, $line, [$name, $line], $target, $name, $state);
        }
    }
}

// ---- 5. Laravel's own compiler as a check of the reader ------------------------------------
if (class_exists(Illuminate\View\Compilers\BladeCompiler::class)) {
    $compiler = new class(new Illuminate\Filesystem\Filesystem(), sys_get_temp_dir()) extends Illuminate\View\Compilers\BladeCompiler {
        public array $seen = [];
        protected function compileStatement($match)
        {
            if (!str_starts_with($match[1], '@')) {
                $this->seen[] = $match[1];
            }
            return parent::compileStatement($match);
        }
        protected function compileComponentTags($value)
        {
            return $value;
        }
        protected function compileClassComponentClosing()
        {
            return '';
        }
    };
    $tagger = new class([], [], $compiler) extends Illuminate\View\Compilers\ComponentTagCompiler {
        public array $seen = [];
        protected function componentString(string $component, array $attributes)
        {
            $this->seen[] = $component;
            return '';
        }
    };
    $own_names = fn (array $names) => array_count_values($names);
    foreach ($read as $file => $view) {
        $source = file_get_contents("$root/$file");
        $compiler->seen = $tagger->seen = [];
        try {
            $compiler->compileString($source);
            $clean = preg_replace('/(?<!@)@verbatim(\s*)(.*?)@endverbatim|\{\{--(.*?)--\}\}/s', '', $source);
            $tagger->compileTags(preg_replace('/<\/?\s*x-slot\b/', '<', $clean));
        } catch (Throwable $error) {
            $check[] = ['error', $file, $error->getMessage(), ''];
            continue;
        }
        $known = fn ($name) => isset($builtin[$name]) || isset(VIEW_AT[$name]);
        $mine = array_count_values(array_filter(array_column($view->directives, 0), $known));
        $theirs = array_count_values(array_filter($compiler->seen, $known));
        // `@php .. @endphp` leaves the text before statements are read, `@class` in a tag is a part of the tag.
        unset($mine['endverbatim'], $theirs['endverbatim']);
        foreach (array_unique([...array_keys($mine), ...array_keys($theirs)]) as $name) {
            if (($mine[$name] ?? 0) !== ($theirs[$name] ?? 0)) {
                $check[] = ["@$name", $file, $mine[$name] ?? 0, $theirs[$name] ?? 0];
            }
        }
        $mine = array_count_values(array_column(array_filter($view->tags, fn ($tag) => $tag[0] !== 'livewire:' && !preg_match('/^slot(:|$)/', $tag[1])), 1));
        $theirs = array_count_values($tagger->seen);
        foreach (array_unique([...array_keys($mine), ...array_keys($theirs)]) as $name) {
            if (($mine[$name] ?? 0) !== ($theirs[$name] ?? 0)) {
                $check[] = ["<x-$name>", $file, $mine[$name] ?? 0, $theirs[$name] ?? 0];
            }
        }
        $check[] = ['total', $file, count($view->directives) + count($view->tags), count($compiler->seen) + count($tagger->seen)];
    }
}

foreach ($context as &$row) {
    $lines = [];
    foreach (explode("\n", $read[$row[0]]->text ?? '') as $index => $text) {
        if (preg_match('/\$' . preg_quote($row[1], '/') . '\b/', $text)) {
            $lines[] = $index + 1;
        }
    }
    $row[] = implode(',', $lines);
}
unset($row);
foreach (['uses' => $uses, 'other' => $other, 'decls' => $decls, 'context' => $context, 'check' => $check] as $name => $rows) {
    $rows = array_map(fn ($row) => implode("\t", $row) . "\n", $rows);
    $rows = array_values(array_unique($rows));
    file_put_contents("$prefix.$name.tsv", implode('', $rows));
    echo "$name ", count($rows), "\n";
}
