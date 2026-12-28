; Pascal and Delphi facts for the extraction engine (src/extract/engine.rs capture convention).
; Method declarations in class bodies are declarations of the `TType.Method` implementations.

(program (moduleName) @name) @definition.module
(program) @entry
(declType name: (identifier) @name type: (declClass)) @definition.class
(declType name: (identifier) @name type: (declIntf)) @definition.interface
(declType name: (identifier) @name type: (type (declEnum))) @definition.enum
; Generic types: `TList<T> = class`, `IRoute<T> = interface`.
(declType name: (genericTpl entity: (identifier) @name) type: (declClass)) @definition.class
(declType name: (genericTpl entity: (identifier) @name) type: (declIntf)) @definition.interface
(declClass (declSection (declProc name: (identifier) @name) @definition.method))
(declIntf (declSection (declProc name: (identifier) @name) @definition.method))
(declClass (declProc name: (identifier) @name) @definition.method)
(defProc header: (declProc name: (identifier) @name)) @definition.function
(defProc header: (declProc name: (genericDot lhs: (identifier) @owner rhs: (identifier) @name))) @definition.method
(defProc header: (declProc name: (genericDot lhs: (genericTpl entity: (identifier) @owner) rhs: (identifier) @name))) @definition.method
; `function TShop.TRow.Load` of a type inside a type.
(defProc header: (declProc name: (genericDot lhs: (genericDot rhs: (identifier) @owner) rhs: (identifier) @name))) @definition.method
(declConsts (declConst name: (identifier) @name) @definition.constant)
(declClass parent: (typeref (identifier) @name)) @reference.inherit
(declClass parent: (typeref (typerefTpl entity: (identifier) @name))) @reference.inherit
(declIntf parent: (typeref (identifier) @name)) @reference.inherit
(declIntf parent: (typeref (typerefTpl entity: (identifier) @name))) @reference.inherit
; `A, B: Integer` declares two.
(declClass (declSection (declField name: (identifier) @field.name @field type: (type) @field.type)))

; One import per unit name (`uses A, B`).
(declUses (moduleName) @import.path @import)

(exprCall entity: (identifier) @name) @reference.call
(exprCall entity: (exprDot lhs: (_) @qualifier rhs: (identifier) @name)) @reference.call
; Parameterless calls written as statements: `Helper;`, `FRows.Clear;`.
(statement (identifier) @name) @reference.call
(statement (exprDot lhs: (_) @qualifier rhs: (identifier) @name)) @reference.call
(typeref (identifier) @name) @reference.type
; Bare names in expressions: parameterless calls (`X := GetPort`), constants and functions
; passed on; locals resolve to nothing.
(assignment rhs: (identifier) @name @reference.value)
(exprArgs (identifier) @name @reference.value)
(exprBrackets (identifier) @name @reference.value)
(exprBinary [lhs: (identifier) rhs: (identifier)] @name @reference.value)
(if condition: (identifier) @name @reference.value)
(ifElse condition: (identifier) @name @reference.value)
(assignment rhs: (exprDot lhs: (_) @qualifier rhs: (identifier) @name)) @reference.call
; A function without parentheses inside an expression: `Load(Config.Name)`, `not Row.Next`.
(_ [
  (exprArgs (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
  (exprBinary (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
  (exprUnary (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
  (exprParens (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
  (exprDot lhs: (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
])
(if condition: (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
(ifElse condition: (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
(while condition: (exprDot lhs: (_) @qualifier rhs: (identifier) @name) @reference.call)
(inherited (kInherited) @qualifier (identifier) @name) @reference.call
(exprUnary operand: (identifier) @name @reference.value)
(exprDot lhs: (identifier) @name @reference.value)
(typerefTpl entity: (identifier) @name) @reference.type
; `TList<T>.Create`: the generic type qualifies the call.
(statement (exprDot lhs: (exprTpl entity: (identifier) @qualifier) rhs: (identifier) @name)) @reference.call
(exprCall entity: (exprDot lhs: (exprTpl entity: (identifier) @qualifier) rhs: (identifier) @name)) @reference.call
(declVar name: (identifier) @binding.name @binding type: (type) @binding.type)
(declArg name: (identifier) @binding.name @binding type: (type) @binding.type)

(exprCall
  entity: (identifier) @_getenv
  args: (exprArgs . (literalString) @env.name)
  (#match? @_getenv "^(?i)GetEnvironmentVariable$")) @env
