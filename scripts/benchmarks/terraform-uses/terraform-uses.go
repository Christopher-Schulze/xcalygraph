// Declarations and references of a Terraform tree, read by HashiCorp's own HCL parser.
//
// Usage: terraform-uses ROOT USES DECLARATIONS UNRESOLVED
//
//	USES: form, source file, line, source address, source line, target file, first line, last line,
//	target address. One row per declaration that a reference may name (overrides repeat it).
//	DECLARATIONS: kind, address, file, first line, last line.
//	UNRESOLVED: reason, form, file, line, address (undeclared names, external modules).
//
// Scope rules: a directory is one module; `for` variables, dynamic block iterators, `each`,
// `count`, `self`, `path` and `terraform` name no declaration; `ignore_changes`, variable types and
// object keys are no references. Test files (`*.tftest.hcl`) read the module of their directory or
// its parent, `run` blocks the module they name. Packer files (`*.pkr.hcl`) form their own module.
// `.tf.json` and other `.hcl` files (Terragrunt, lock files) are not read.
package main

import (
	"bufio"
	"fmt"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"

	"github.com/hashicorp/hcl/v2"
	"github.com/hashicorp/hcl/v2/hclsyntax"
	"github.com/zclconf/go-cty/cty"
)

type declaration struct {
	kind, address, file string
	first, last         int
}

type module struct {
	dir      string
	declared map[string][]declaration
	sources  map[string]string // module call -> source argument
}

type source struct {
	file, address string
	line          int
}

type reader struct {
	root       string
	modules    map[string]*module
	uses       map[string]bool
	unresolved map[string]bool
	files      map[string]bool
}

// scope says where the names of an expression are looked up.
type scope struct {
	module *module
	local  map[string][]declaration // data of a check block
	hidden map[string]bool          // dynamic block iterators
	test   *module                  // the test file: `run.NAME`
	from   source
}

func main() {
	if len(os.Args) != 5 {
		fmt.Fprintln(os.Stderr, "usage: terraform-uses ROOT USES DECLARATIONS UNRESOLVED")
		os.Exit(2)
	}
	r := &reader{root: os.Args[1], modules: map[string]*module{}, uses: map[string]bool{},
		unresolved: map[string]bool{}, files: map[string]bool{}}
	bodies := map[string]*hclsyntax.Body{}
	failed := 0
	err := filepath.WalkDir(r.root, func(full string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if entry.IsDir() {
			if entry.Name() == ".git" || entry.Name() == ".terraform" {
				return filepath.SkipDir
			}
			return nil
		}
		name, err := filepath.Rel(r.root, full)
		if err != nil {
			return err
		}
		name = filepath.ToSlash(name)
		r.files[name] = true
		if kindOf(name) == "" || !entry.Type().IsRegular() {
			return nil
		}
		text, err := os.ReadFile(full)
		if err != nil {
			return err
		}
		file, problems := hclsyntax.ParseConfig(text, name, hcl.InitialPos)
		if problems.HasErrors() {
			failed++
			fmt.Fprintf(os.Stderr, "not parsed: %s\n", problems.Error())
			return nil
		}
		bodies[name] = file.Body.(*hclsyntax.Body)
		return nil
	})
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	names := make([]string, 0, len(bodies))
	for name := range bodies {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		if kindOf(name) != "vars" {
			r.declare(name, bodies[name])
		}
	}
	for _, name := range names {
		r.read(name, bodies[name])
	}
	var declared []string
	for _, module := range r.modules {
		for _, all := range module.declared {
			for _, d := range all {
				declared = append(declared, fmt.Sprintf("%s\t%s\t%s\t%d\t%d", d.kind, d.address, d.file, d.first, d.last))
			}
		}
	}
	for index, rows := range [][]string{keys(r.uses), declared, keys(r.unresolved)} {
		if err := write(os.Args[index+2], rows); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
	}
	fmt.Fprintf(os.Stderr, "files %d, not parsed %d, declarations %d, uses %d, unresolved %d\n",
		len(names)+failed, failed, len(declared), len(r.uses), len(r.unresolved))
}

func keys(set map[string]bool) []string {
	rows := make([]string, 0, len(set))
	for row := range set {
		rows = append(rows, row)
	}
	return rows
}

func write(name string, rows []string) error {
	sort.Strings(rows)
	file, err := os.Create(name)
	if err != nil {
		return err
	}
	out := bufio.NewWriter(file)
	for _, row := range rows {
		fmt.Fprintln(out, row)
	}
	if err := out.Flush(); err != nil {
		return err
	}
	return file.Close()
}

func kindOf(name string) string {
	switch {
	case strings.HasSuffix(name, ".tftest.hcl"):
		return "test"
	case strings.HasSuffix(name, ".pkr.hcl"):
		return "packer"
	case strings.HasSuffix(name, ".tf"):
		return "terraform"
	case strings.HasSuffix(name, ".tfvars"):
		return "vars"
	}
	return ""
}

func (r *reader) module(key string) *module {
	found := r.modules[key]
	if found == nil {
		found = &module{dir: key, declared: map[string][]declaration{}, sources: map[string]string{}}
		r.modules[key] = found
	}
	return found
}

// home is the module that a file declares into.
func (r *reader) home(name string) *module {
	switch kindOf(name) {
	case "test":
		return r.module("test:" + name)
	case "packer":
		return r.module("packer:" + path.Dir(name))
	}
	return r.module(path.Dir(name))
}

// under is the module that a test or a variable file is written for.
func (r *reader) under(name string) *module {
	dir := path.Dir(name)
	for at := dir; ; at = path.Dir(at) {
		if found := r.modules[at]; found != nil {
			return found
		}
		if at == "." || kindOf(name) == "vars" {
			return r.module(dir)
		}
	}
}

func literal(expression hclsyntax.Expression) string {
	if len(hclsyntax.Variables(expression)) > 0 {
		return ""
	}
	value, problems := expression.Value(nil)
	if problems.HasErrors() || value.IsNull() || !value.IsKnown() || value.Type() != cty.String {
		return ""
	}
	return value.AsString()
}

func addressOf(block *hclsyntax.Block) string {
	labels := strings.Join(block.Labels, ".")
	switch block.Type {
	case "resource":
		return labels
	case "variable":
		return "var." + labels
	case "provider":
		if alias := block.Body.Attributes["alias"]; alias != nil {
			return "provider." + labels + "." + literal(alias.Expr)
		}
		return "provider." + labels
	}
	if labels == "" {
		return block.Type
	}
	return block.Type + "." + labels
}

func span(name string, r hcl.Range, kind, address string) declaration {
	return declaration{kind, address, name, r.Start.Line, r.End.Line}
}

func blockRange(block *hclsyntax.Block) hcl.Range {
	return hcl.RangeBetween(block.TypeRange, block.CloseBraceRange)
}

func (r *reader) declare(name string, body *hclsyntax.Body) {
	home := r.home(name)
	add := func(d declaration) { home.declared[d.address] = append(home.declared[d.address], d) }
	for _, block := range body.Blocks {
		switch block.Type {
		case "locals":
			for _, attribute := range block.Body.Attributes {
				add(span(name, attribute.SrcRange, "local", "local."+attribute.Name))
			}
		case "terraform":
			add(span(name, blockRange(block), "terraform", "terraform"))
			for _, inner := range block.Body.Blocks {
				if inner.Type != "required_providers" {
					continue
				}
				for _, attribute := range inner.Body.Attributes {
					object, ok := attribute.Expr.(*hclsyntax.ObjectConsExpr)
					if !ok {
						continue
					}
					for _, item := range object.Items {
						if hcl.ExprAsKeyword(item.KeyExpr) != "configuration_aliases" {
							continue
						}
						for _, alias := range hclsyntax.Variables(item.ValueExpr) {
							add(span(name, alias.SourceRange(), "configuration_alias", "provider."+strings.Join(steps(alias), ".")))
						}
					}
				}
			}
		default:
			add(span(name, blockRange(block), block.Type, addressOf(block)))
			if block.Type == "module" {
				if attribute := block.Body.Attributes["source"]; attribute != nil {
					home.sources[strings.Join(block.Labels, ".")] = literal(attribute.Expr)
				}
			}
			if block.Type == "check" {
				for _, inner := range block.Body.Blocks {
					if inner.Type == "data" {
						home.declared["check:"+addressOf(block)+":"+addressOf(inner)] =
							[]declaration{span(name, blockRange(inner), "check data", addressOf(inner))}
					}
				}
			}
		}
	}
}

// steps are the attribute names of a traversal; indexes are left out, a splat too.
func steps(traversal hcl.Traversal) []string {
	var names []string
	for _, step := range traversal {
		switch step := step.(type) {
		case hcl.TraverseRoot:
			names = append(names, step.Name)
		case hcl.TraverseAttr:
			names = append(names, step.Name)
		}
	}
	return names
}

// called is the directory of a local module source.
func (r *reader) called(from *module, source string) (*module, bool) {
	if !strings.HasPrefix(source, "./") && !strings.HasPrefix(source, "../") && source != "." && source != ".." {
		return nil, false
	}
	found := r.modules[path.Join(from.dir, source)]
	return found, found != nil
}

func (r *reader) read(name string, body *hclsyntax.Body) {
	kind := kindOf(name)
	home := r.home(name)
	in := scope{module: home, hidden: map[string]bool{}, from: source{name, "file", 1}}
	switch kind {
	case "vars":
		in.module = r.under(name)
		for _, attribute := range body.Attributes {
			r.use(in, "tfvars", "var."+attribute.Name, attribute.NameRange.Start.Line)
		}
		return
	case "test":
		in.module, in.test = r.under(name), home
	}
	for _, block := range body.Blocks {
		inner := in
		inner.from = source{name, addressOf(block), block.TypeRange.Start.Line}
		switch block.Type {
		case "locals":
			for _, attribute := range block.Body.Attributes {
				inner.from = source{name, "local." + attribute.Name, attribute.NameRange.Start.Line}
				r.expression(inner, "reference", attribute.Expr)
			}
			continue
		case "terraform":
			continue
		case "module":
			r.module_call(inner, home, block)
		case "check":
			inner.local = map[string][]declaration{}
			for _, data := range block.Body.Blocks {
				if data.Type == "data" {
					inner.local[addressOf(data)] = home.declared["check:"+addressOf(block)+":"+addressOf(data)]
				}
			}
		case "run":
			for _, other := range block.Body.Blocks {
				if other.Type != "module" || other.Body.Attributes["source"] == nil {
					continue
				}
				attribute := other.Body.Attributes["source"]
				target, ok := r.called(in.module, literal(attribute.Expr))
				if !ok {
					target = &module{declared: map[string][]declaration{}, sources: map[string]string{}}
				}
				inner.module = target
			}
			r.test_variables(inner, block.Body)
		case "variables":
			for _, attribute := range block.Body.Attributes {
				r.use(inner, "test variable", "var."+attribute.Name, attribute.NameRange.Start.Line)
			}
		}
		r.body(inner, block.Type, block.Body)
	}
}

func (r *reader) test_variables(in scope, body *hclsyntax.Body) {
	for _, block := range body.Blocks {
		if block.Type == "variables" {
			for _, attribute := range block.Body.Attributes {
				r.use(in, "test variable", "var."+attribute.Name, attribute.NameRange.Start.Line)
			}
		}
	}
}

// module_call links a module block to the files and variables of a local module.
func (r *reader) module_call(in scope, home *module, block *hclsyntax.Block) {
	attribute := block.Body.Attributes["source"]
	if attribute == nil {
		return
	}
	line := attribute.NameRange.Start.Line
	target, ok := r.called(home, literal(attribute.Expr))
	if !ok {
		r.unresolved[fmt.Sprintf("external module\tsource\t%s\t%d\t%s", in.from.file, line, literal(attribute.Expr))] = true
		return
	}
	for name := range r.files {
		if path.Dir(name) == target.dir && kindOf(name) == "terraform" {
			r.emit("source", in.from, line, declaration{"file", name, name, 1, 1})
		}
	}
	for _, argument := range block.Body.Attributes {
		switch argument.Name {
		case "source", "version", "count", "for_each", "providers", "depends_on":
			continue
		}
		called := in
		called.module, called.local = target, nil
		r.use(called, "argument", "var."+argument.Name, argument.NameRange.Start.Line)
	}
}

func (r *reader) body(in scope, holder string, body *hclsyntax.Body) {
	for _, attribute := range body.Attributes {
		switch {
		case holder == "variable" && attribute.Name == "type", holder == "lifecycle" && attribute.Name == "ignore_changes":
			continue
		case attribute.Name == "provider" && (holder == "resource" || holder == "data" || holder == "import" || holder == "ephemeral"):
			r.provider(in, attribute.Expr)
			continue
		case attribute.Name == "providers" && (holder == "module" || holder == "run"):
			if object, ok := attribute.Expr.(*hclsyntax.ObjectConsExpr); ok {
				for _, item := range object.Items {
					r.provider(in, item.ValueExpr)
				}
			}
			continue
		case attribute.Name == "depends_on" || holder == "build" && attribute.Name == "sources":
			r.quoted(in, attribute.Expr)
		}
		form := "reference"
		if attribute.Name == "depends_on" {
			form = "depends_on"
		}
		r.expression(in, form, attribute.Expr)
	}
	for _, block := range body.Blocks {
		inner := in
		if block.Type == "dynamic" && len(block.Labels) == 1 {
			// The iterator is known inside `content`, not in `for_each`.
			if each := block.Body.Attributes["for_each"]; each != nil {
				r.expression(in, "reference", each.Expr)
			}
			iterator := block.Labels[0]
			if named := block.Body.Attributes["iterator"]; named != nil {
				if keyword := hcl.ExprAsKeyword(named.Expr); keyword != "" {
					iterator = keyword
				}
			}
			inner.hidden = map[string]bool{iterator: true}
			for name := range in.hidden {
				inner.hidden[name] = true
			}
			if labels := block.Body.Attributes["labels"]; labels != nil {
				r.expression(inner, "reference", labels.Expr)
			}
			for _, content := range block.Body.Blocks {
				r.body(inner, block.Labels[0], content.Body)
			}
			continue
		}
		r.body(inner, block.Type, block.Body)
	}
}

// provider reads `aws.west` as the provider block with that alias.
func (r *reader) provider(in scope, expression hclsyntax.Expression) {
	name := literal(expression)
	if name == "" {
		traversal, problems := hcl.AbsTraversalForExpr(expression)
		if problems.HasErrors() {
			return
		}
		name = strings.Join(steps(traversal), ".")
	}
	if in.test != nil && in.test.declared["provider."+name] != nil {
		in.module = in.test
	}
	r.use(in, "provider", "provider."+name, expression.Range().Start.Line)
}

// quoted reads the addresses that Terraform accepts in strings, as in `depends_on = ["a_b.c"]`.
func (r *reader) quoted(in scope, expression hclsyntax.Expression) {
	list, ok := expression.(*hclsyntax.TupleConsExpr)
	if !ok {
		return
	}
	for _, item := range list.Exprs {
		text := literal(item)
		if text == "" {
			continue
		}
		traversal, problems := hclsyntax.ParseTraversalAbs([]byte(text), "", hcl.InitialPos)
		if !problems.HasErrors() {
			r.traversal(in, "quoted", traversal, item.Range().Start.Line)
		}
	}
}

func (r *reader) expression(in scope, form string, expression hclsyntax.Expression) {
	for _, traversal := range hclsyntax.Variables(expression) {
		r.traversal(in, form, traversal, traversal.SourceRange().Start.Line)
	}
	// Outputs behind an index or a splat: `module.m[each.key].id`, `module.m[*].id`.
	hclsyntax.VisitAll(expression, func(node hclsyntax.Node) hcl.Diagnostics {
		switch node := node.(type) {
		case *hclsyntax.RelativeTraversalExpr:
			if index, ok := node.Source.(*hclsyntax.IndexExpr); ok {
				r.behind(in, index.Collection, node.Traversal)
			}
		case *hclsyntax.SplatExpr:
			if each, ok := node.Each.(*hclsyntax.RelativeTraversalExpr); ok {
				r.behind(in, node.Source, each.Traversal)
			}
		case *hclsyntax.FunctionCallExpr:
			r.path(in, node)
		}
		return nil
	})
}

func (r *reader) behind(in scope, holder hclsyntax.Expression, rest hcl.Traversal) {
	collection, ok := holder.(*hclsyntax.ScopeTraversalExpr)
	if !ok || collection.Traversal.RootName() != "module" {
		return
	}
	names := append(steps(collection.Traversal), steps(rest)...)
	if len(steps(collection.Traversal)) == 2 && len(names) >= 3 {
		r.output(in, names[1], names[2], rest.SourceRange().Start.Line)
	}
}

func (r *reader) traversal(in scope, form string, traversal hcl.Traversal, line int) {
	names := steps(traversal)
	if len(names) < 2 || in.hidden[names[0]] {
		return
	}
	if names[0] == "resource" && len(names) > 2 {
		names = names[1:]
	}
	switch names[0] {
	case "each", "count", "self", "path", "terraform":
		return
	case "var", "local":
		r.use(in, form, names[0]+"."+names[1], line)
	case "module":
		r.use(in, form, "module."+names[1], line)
		if len(names) > 2 {
			r.output(in, names[1], names[2], line)
		}
	case "data", "ephemeral", "source":
		if len(names) > 2 {
			r.use(in, form, strings.Join(names[:3], "."), line)
		}
	case "run":
		if in.test != nil {
			in.module = in.test
			r.use(in, form, "run."+names[1], line)
		}
	default:
		r.use(in, form, names[0]+"."+names[1], line)
	}
}

func (r *reader) output(in scope, call, name string, line int) {
	text, known := in.module.sources[call]
	if !known {
		return
	}
	target, ok := r.called(in.module, text)
	if !ok {
		r.unresolved[fmt.Sprintf("external module\toutput\t%s\t%d\tmodule.%s.%s", in.from.file, line, call, name)] = true
		return
	}
	in.module, in.local = target, nil
	r.use(in, "output", "output."+name, line)
}

// path links `file("${path.module}/x")` and its relatives to the file they name.
func (r *reader) path(in scope, call *hclsyntax.FunctionCallExpr) {
	if call.Name != "templatefile" && !strings.HasPrefix(call.Name, "file") || call.Name == "fileset" || len(call.Args) == 0 {
		return
	}
	template, ok := call.Args[0].(*hclsyntax.TemplateExpr)
	if !ok || strings.Contains(in.module.dir, ":") {
		return
	}
	text := ""
	for _, part := range template.Parts {
		if traversal, ok := part.(*hclsyntax.ScopeTraversalExpr); ok && strings.Join(steps(traversal.Traversal), ".") == "path.module" {
			text += in.module.dir
		} else if value, ok := part.(*hclsyntax.LiteralValueExpr); ok && value.Val.Type() == cty.String {
			text += value.Val.AsString()
		} else {
			return
		}
	}
	line := call.Args[0].Range().Start.Line
	name := path.Clean(text)
	if r.files[name] {
		r.emit("file", in.from, line, declaration{"file", name, name, 1, 1})
	} else {
		r.unresolved[fmt.Sprintf("no such file\tfile\t%s\t%d\t%s", in.from.file, line, name)] = true
	}
}

func (r *reader) use(in scope, form, address string, line int) {
	found := in.local[address]
	if found == nil {
		found = in.module.declared[address]
	}
	if found == nil {
		r.unresolved[fmt.Sprintf("undeclared\t%s\t%s\t%d\t%s", form, in.from.file, line, address)] = true
		return
	}
	for _, target := range found {
		if target.file == in.from.file && target.address == in.from.address {
			return
		}
	}
	for _, target := range found {
		r.emit(form, in.from, line, target)
	}
}

func (r *reader) emit(form string, from source, line int, to declaration) {
	r.uses[fmt.Sprintf("%s\t%s\t%d\t%s\t%d\t%s\t%d\t%d\t%s", form, from.file, line, from.address, from.line,
		to.file, to.first, to.last, to.address)] = true
}
