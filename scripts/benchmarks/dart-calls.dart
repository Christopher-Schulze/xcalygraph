// Calls and overrides of Dart sources in the form that score-call-oracle.py reads.
// Usage: dart run dart-calls.dart ROOT CALLS METHODS
// Used by measure-dart-oracle.sh.
import 'dart:io';

import 'package:analyzer/dart/analysis/analysis_context_collection.dart';
import 'package:analyzer/dart/analysis/results.dart';
import 'package:analyzer/dart/ast/ast.dart';
import 'package:analyzer/dart/ast/visitor.dart';
import 'package:analyzer/dart/element/element.dart';

late final String root;
final calls = <String>{};
final methods = <String>{};
final heads = <Element, String>{};

Future<void> main(List<String> arguments) async {
  root = Directory(arguments[0]).resolveSymbolicLinksSync();
  final collection = AnalysisContextCollection(includedPaths: [root]);
  final units = <ResolvedUnitResult>[];
  for (final context in collection.contexts) {
    for (final path in context.contextRoot.analyzedFiles()) {
      if (!path.endsWith('.dart') || path.contains('/.dart_tool/')) continue;
      final unit = await context.currentSession.getResolvedUnit(path);
      if (unit is ResolvedUnitResult) units.add(unit);
    }
  }
  for (final unit in units) {
    unit.unit.accept(Heads(unit));
  }
  for (final unit in units) {
    unit.unit.accept(Calls(unit));
  }
  File(arguments[1]).writeAsStringSync(calls.join());
  File(arguments[2]).writeAsStringSync(methods.join());
}

/// The file, first line and line of the name of every declaration.
class Heads extends GeneralizingAstVisitor<void> {
  Heads(this.unit);
  final ResolvedUnitResult unit;

  @override
  void visitNode(AstNode node) {
    if (node is Declaration) {
      final element = node.declaredFragment?.element;
      if (element != null) {
        int line(int offset) => unit.lineInfo.getLocation(offset).lineNumber;
        final first = node is AnnotatedNode ? node.firstTokenAfterCommentAndMetadata.offset : node.offset;
        final name = element.firstFragment.nameOffset ?? first;
        final start = line(node.offset) < line(first) ? line(node.offset) : line(first);
        heads[element.baseElement] = '${unit.path.substring(root.length + 1)}\t$start\t${line(name < first ? first : name)}';
      }
    }
    super.visitNode(node);
  }
}

class Calls extends RecursiveAstVisitor<void> {
  Calls(this.unit);
  final ResolvedUnitResult unit;

  void add(Element? element, String written, int offset) {
    var target = element?.baseElement;
    var name = written;
    // SilphScope names the class that a constructor creates.
    if (target is ConstructorElement) {
      if (target.name == null || target.name == 'new' || !heads.containsKey(target)) {
        target = target.enclosingElement;
        name = target.name ?? written;
      }
    }
    final place = heads[target];
    if (place == null) return;
    final line = unit.lineInfo.getLocation(offset).lineNumber;
    calls.add('call\t${unit.path.substring(root.length + 1)}\t$line\t$place\t$name\n');
  }

  @override
  void visitMethodInvocation(MethodInvocation node) {
    add(node.methodName.element, node.methodName.name, node.methodName.offset);
    super.visitMethodInvocation(node);
  }

  @override
  void visitInstanceCreationExpression(InstanceCreationExpression node) {
    final name = node.constructorName;
    add(name.element, name.name?.name ?? name.type.name.lexeme, name.name?.offset ?? name.type.name.offset);
    super.visitInstanceCreationExpression(node);
  }

  @override
  void visitMethodDeclaration(MethodDeclaration node) {
    final element = node.declaredFragment?.element;
    final owner = element?.enclosingElement;
    if (element != null && owner is InterfaceElement && heads[element] != null) {
      final over = <String>{};
      for (final above in owner.allSupertypes) {
        final same = above.element.methods.where((one) => one.name == element.name);
        over.addAll(same.map((one) => heads[one]).whereType<String>().map((one) => one.replaceAll('\t', ':')));
      }
      if (over.isNotEmpty) methods.add('${heads[element]}\t${element.name}\t${over.join(';')}\n');
    }
    super.visitMethodDeclaration(node);
  }
}
