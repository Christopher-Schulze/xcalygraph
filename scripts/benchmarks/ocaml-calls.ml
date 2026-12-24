(* Uses of functions in OCaml sources as the compiler resolves them, from its typed trees.
   Usage: ocaml -I +compiler-libs ocamlcommon.cma ocaml-calls.ml ROOT BUILD CALLS METHODS
     BUILD holds the `*.cmt` files of `dune build @check`. A value that an interface declares is
     traced to the one definition of its name in the implementation beside it. Locals are left out.
   Used by measure-ocaml-oracle.sh. *)

let root, build, calls, methods = Sys.argv.(1), Sys.argv.(2), Sys.argv.(3), Sys.argv.(4)

let rec files folder =
  Array.to_list (Sys.readdir folder)
  |> List.concat_map (fun name ->
      let path = Filename.concat folder name in
      if Sys.is_directory path then files path
      else if Filename.check_suffix name ".cmt" then [ path ] else [])

let line (loc : Location.t) = loc.loc_start.pos_lnum
let last (loc : Location.t) = loc.loc_end.pos_lnum
let file (loc : Location.t) = loc.loc_start.pos_fname
let known = Hashtbl.create 64

let in_root path =
  match Hashtbl.find_opt known path with
  | Some found -> found
  | None ->
    let found = path <> "" && Sys.file_exists (Filename.concat root path) in
    Hashtbl.add known path found; found

(* Definitions of modules by file and name. *)
let defined : (string * string, int * int) Hashtbl.t = Hashtbl.create 4096
let at : (string * int, string) Hashtbl.t = Hashtbl.create 4096
let define path name loc =
  if in_root path && not (List.mem (line loc, last loc) (Hashtbl.find_all defined (path, name))) then begin
    Hashtbl.add defined (path, name) (line loc, last loc);
    Hashtbl.replace at (path, line loc) name
  end

let structures =
  files build |> List.filter_map (fun path ->
    match (Cmt_format.read_cmt path).cmt_annots with
    | Implementation tree -> Some tree
    | _ | (exception _) -> None)

let definitions =
  let open Tast_iterator in
  let structure_item self (item : Typedtree.structure_item) =
    (match item.str_desc with
     | Tstr_value (_, bindings) ->
       List.iter (fun (binding : Typedtree.value_binding) ->
         List.iter (fun ident -> define (file binding.vb_loc) (Ident.name ident) binding.vb_loc)
           (Typedtree.pat_bound_idents binding.vb_pat)) bindings
     | Tstr_primitive value -> define (file value.val_loc) (Ident.name value.val_id) value.val_loc
     | _ -> ());
    default_iterator.structure_item self item in
  { default_iterator with structure_item }

let rows = Hashtbl.create 4096

let uses =
  let open Tast_iterator in
  let expr self (expression : Typedtree.expression) =
    (match expression.exp_desc with
     | Texp_ident (path, _, value) ->
       let name = Path.last path in
       let source = file expression.exp_loc and target = file value.val_loc in
       let target, places =
         if Filename.check_suffix target ".mli" then
           let target = Filename.chop_suffix target "i" in
           target, Hashtbl.find_all defined (target, name)
         else
           target,
           List.filter (fun (first, last) -> first <= line value.val_loc && line value.val_loc <= last)
             (Hashtbl.find_all defined (target, name)) in
       (* A variable of a function starts behind the definition around it. *)
       (match places with
        | [ (first, last) ] when in_root source && not expression.exp_loc.loc_ghost
                                 (* A call of itself is no relation. *)
                                 && not (source = target && first <= line expression.exp_loc
                                         && line expression.exp_loc <= last)
                                 && (match path with Pident _ -> Hashtbl.mem at (target, line value.val_loc) | _ -> true) ->
          let row = Printf.sprintf "call\t%s\t%d\t%s\t%d\t%d\t%s" source
              expression.exp_loc.loc_end.pos_lnum target first last name in
          Hashtbl.replace rows row ()
        | _ -> ())
     | _ -> ());
    default_iterator.expr self expression in
  { default_iterator with expr }

let () =
  List.iter (definitions.structure definitions) structures;
  List.iter (uses.structure uses) structures;
  let out = open_out calls in
  Hashtbl.fold (fun row () rows -> row :: rows) rows [] |> List.sort compare
  |> List.iter (fun row -> output_string out (row ^ "\n"));
  close_out out;
  close_out (open_out methods)
