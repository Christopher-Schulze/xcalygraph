<?php

// Calls of PHP sources as PHPStan resolves them, written by a rule that reports nothing.
// CALL_ROOT, CALLS and METHODS in the environment name the sources and the two tables. A call of
// `new Row()` counts as the class `Row`; a call on a value without a known class is left out.
// Used by measure-php-oracle.sh.

declare(strict_types=1);

use PhpParser\Node;
use PHPStan\Analyser\Scope;
use PHPStan\Reflection\ClassReflection;
use PHPStan\Reflection\ReflectionProvider;
use PHPStan\Rules\Rule;

/** @implements Rule<Node> */
final class CallTable implements Rule
{
    private string $root;

    public function __construct(private ReflectionProvider $known)
    {
        $this->root = realpath((string) getenv('CALL_ROOT')) . '/';
    }

    public function getNodeType(): string
    {
        return Node::class;
    }

    public function processNode(Node $node, Scope $scope): array
    {
        $file = $scope->isInTrait() ? (string) $scope->getTraitReflection()->getFileName() : $scope->getFile();
        if ($node instanceof Node\Expr\MethodCall || $node instanceof Node\Expr\NullsafeMethodCall) {
            if ($node->name instanceof Node\Identifier) {
                foreach ($scope->getType($node->var)->getObjectClassReflections() as $class) {
                    $this->method($file, $node->name, $class, $node->name->toString());
                }
            }
        } elseif ($node instanceof Node\Expr\StaticCall) {
            if ($node->name instanceof Node\Identifier) {
                $classes = $node->class instanceof Node\Name
                    ? $this->named($scope->resolveName($node->class))
                    : $scope->getType($node->class)->getObjectClassReflections();
                foreach ($classes as $class) {
                    $this->method($file, $node->name, $class, $node->name->toString());
                }
            }
        } elseif ($node instanceof Node\Expr\New_ && $node->class instanceof Node\Name) {
            foreach ($this->named($scope->resolveName($node->class)) as $class) {
                $made = $class->getNativeReflection();
                $this->call($file, $node->class->getStartLine(), $class->getFileName(), $made->getStartLine(), $made->getStartLine(), $made->getShortName());
            }
        } elseif ($node instanceof Node\Expr\FuncCall && $node->name instanceof Node\Name) {
            if ($this->known->hasFunction($node->name, $scope)) {
                $name = $this->known->getFunction($node->name, $scope)->getName();
                if (function_exists($name)) {
                    $made = new ReflectionFunction($name);
                    $this->call($file, $node->name->getStartLine(), $made->getFileName() ?: null, $made->getStartLine(), $made->getEndLine(), $made->getShortName());
                }
            }
        } elseif ($node instanceof Node\Stmt\ClassMethod && $scope->getClassReflection() !== null) {
            $this->overridden($scope->getClassReflection(), $node, $file);
        }

        return [];
    }

    /** @return list<ClassReflection> */
    private function named(string $class): array
    {
        return $this->known->hasClass($class) ? [$this->known->getClass($class)] : [];
    }

    private function method(string $file, Node $at, ClassReflection $class, string $name): void
    {
        $native = $class->getNativeReflection();
        if ($native->hasMethod($name)) {
            $method = $native->getMethod($name);
            $this->call($file, $at->getStartLine(), $method->getFileName() ?: null, $method->getStartLine(), $method->getEndLine(), $method->getName());
        }
    }

    private function call(string $file, int $line, ?string $target, int|false $first, int|false $last, string $name): void
    {
        if ($target !== null && $first && $last && str_starts_with($file, $this->root) && $this->own($target)) {
            $this->row('CALLS', ['call', substr($file, strlen($this->root)), $line, substr($target, strlen($this->root)), $first, $last, $name]);
        }
    }

    private function overridden(ClassReflection $class, Node\Stmt\ClassMethod $node, string $file): void
    {
        $over = [];
        foreach ($class->getAncestors() as $above) {
            $native = $above->getNativeReflection();
            if ($above->getName() !== $class->getName() && $native->hasMethod($node->name->toString())) {
                $method = $native->getMethod($node->name->toString());
                if ($method->getFileName() && $this->own($method->getFileName())) {
                    $over[] = substr($method->getFileName(), strlen($this->root)) . ":{$method->getStartLine()}:{$method->getEndLine()}";
                }
            }
        }
        if ($over !== [] && $this->own($file)) {
            $this->row('METHODS', [substr($file, strlen($this->root)), $node->getStartLine(), $node->getEndLine(), $node->name->toString(), implode(';', array_unique($over))]);
        }
    }

    private function own(string $file): bool
    {
        return str_starts_with($file, $this->root) && !str_contains($file, '/vendor/');
    }

    /** @param list<int|string|false> $columns */
    private function row(string $table, array $columns): void
    {
        file_put_contents((string) getenv($table), implode("\t", $columns) . "\n", FILE_APPEND);
    }
}
