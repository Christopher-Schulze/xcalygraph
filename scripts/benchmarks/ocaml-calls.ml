(* Uses of functions in OCaml sources as the compiler resolves them, from its typed trees.
   Usage: ocaml -I +compiler-libs ocamlcommon.cma ocaml-calls.ml ROOT BUILD CALLS METHODS COMPILED
     BUILD holds the `*.cmt` and `*.cmti` files of `dune build @check`. A value that an interface
     declares is traced to the last definition of its path in the implementation beside it. Locals
     are left out, and lines where one use of a name has no single definition. COMPILED gets all
     lines of the sources but those of a branch (`[@@@if ..] .. [@@@else_] ..`) that the build left
     out: no definition of it is in the typed trees.
   Used by measure-ocaml-oracle.sh. *)

let root, build, calls, methods, compiled =
  Sys.argv.(1), Sys.argv.(2), Sys.argv.(3), Sys.argv.(4), Sys.argv.(5)

let rec files suffix folder =
  Array.to_list (Sys.readdir folder)
  |> List.concat_map (fun name ->
      let path = Filename.concat folder name in
      if Sys.is_directory path then files suffix path
      else if Filename.check_suffix name suffix then [ path ] else [])

let file (loc : Location.t) = loc.loc_start.pos_fname
let known = Hashtbl.create 64

let lines path =
  In_channel.with_open_bin path In_channel.input_all |> String.split_on_char '\n' |> Array.of_list

(* The lines of a preprocessed file by the line that its positions name: a preprocessor may write
   `#12 "a.ml"` in front of line 13. dune keeps the text as `a.pp.ml`. *)
let moved : (string, (int, int) Hashtbl.t) Hashtbl.t = Hashtbl.create 64
let table path =
  match Hashtbl.find_opt moved path with
  | Some table -> table
  | None ->
    let table = Hashtbl.create 16 in
    Hashtbl.add moved path table;
    let suffix = match Filename.extension path with ".mll" -> ".ml" | suffix -> suffix in
    let made = Filename.concat build (Filename.remove_extension path ^ ".pp" ^ suffix) in
    let written = Filename.concat root path in
    if path <> "" && Sys.file_exists made && Sys.file_exists written then begin
      let text = lines made and source = lines written in
      (* The syntax tree of a ppx starts with its magic number. *)
      if not (String.starts_with ~prefix:"Caml1999" text.(0)) then begin
        let stated = ref 1 and shift = ref 0 and first = ref false in
        let here = ref (suffix = Filename.extension path) in
        Array.iter (fun line ->
          match Scanf.sscanf_opt line "# %d %S" (fun number name -> number, name) with
          | Some (number, name) -> stated := number; here := name = path; first := !here
          | None when !here ->
            if !first then begin
              let at step =
                let index = !stated - 1 + step in
                index >= 0 && index < Array.length source && source.(index) = line in
              shift := if at 1 && not (at 0) then 1 else 0;
              first := false
            end;
            if !shift <> 0 then Hashtbl.replace table !stated (!stated + !shift);
            incr stated
          | None -> ()) text
      end
    end;
    table

let real path number = Option.value ~default:number (Hashtbl.find_opt (table path) number)
let line (loc : Location.t) = real (file loc) loc.loc_start.pos_lnum
let last (loc : Location.t) = real (file loc) loc.loc_end.pos_lnum

let in_root path =
  match Hashtbl.find_opt known path with
  | Some found -> found
  | None ->
    let found = path <> "" && Sys.file_exists (Filename.concat root path) in
    Hashtbl.add known path found; found

(* Definitions of modules by file and name. *)
let defined : (string * string, int * int) Hashtbl.t = Hashtbl.create 4096
let at : (string * int, string) Hashtbl.t = Hashtbl.create 4096
(* The same by the path of modules inside the file, the last definition. *)
let by_path : (string * string, int * int) Hashtbl.t = Hashtbl.create 4096
(* The modules around the current item, the innermost first. *)
let around = ref []
let within (id : Ident.t option) walk =
  let outer = !around in
  around := Option.fold ~none:"_" ~some:Ident.name id :: outer;
  walk ();
  around := outer
let placed name = String.concat "." (List.rev (name :: !around))
let define path name loc =
  if in_root path then begin
    if not (List.mem (line loc, last loc) (Hashtbl.find_all defined (path, name))) then begin
      Hashtbl.add defined (path, name) (line loc, last loc);
      Hashtbl.replace at (path, line loc) name
    end;
    Hashtbl.replace by_path (path, placed name) (line loc, last loc)
  end

let annotations suffix =
  files suffix build |> List.filter_map (fun path ->
    match (Cmt_format.read_cmt path).cmt_annots with
    | annotations -> Some annotations
    | exception _ -> None)

let structures =
  annotations ".cmt" |> List.filter_map (function
    | Cmt_format.Implementation tree -> Some tree
    | _ -> None)

let interfaces =
  annotations ".cmti" |> List.filter_map (function
    | Cmt_format.Interface tree -> Some tree
    | _ -> None)

(* The path of each value that an interface declares, by its line. *)
let declared : (string * int, string) Hashtbl.t = Hashtbl.create 4096
let declarations =
  let open Tast_iterator in
  let signature_item self (item : Typedtree.signature_item) =
    match item.sig_desc with
    | Tsig_value value ->
      Hashtbl.replace declared (file value.val_loc, line value.val_loc) (placed (Ident.name value.val_id))
    | Tsig_module inner -> within inner.md_id (fun () -> default_iterator.signature_item self item)
    (* The values of a module type belong to no module. *)
    | Tsig_modtype _ -> ()
    | _ -> default_iterator.signature_item self item in
  { default_iterator with signature_item }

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
  let module_binding self (binding : Typedtree.module_binding) =
    within binding.mb_id (fun () -> default_iterator.module_binding self binding) in
  (* A module inside of an expression or in front of a functor gives the file no names. *)
  let expr self expression = within None (fun () -> default_iterator.expr self expression) in
  let module_expr self (body : Typedtree.module_expr) =
    match body.mod_desc with
    | Tmod_apply (made, argument, _) ->
      self.module_expr self made;
      within None (fun () -> self.module_expr self argument)
    | _ -> default_iterator.module_expr self body in
  { default_iterator with structure_item; module_binding; expr; module_expr }

(* Each row with its file, line and name; and those of uses without a single definition: another
   use of the name on the line would stand for them. *)
let rows = Hashtbl.create 4096
let unclear = Hashtbl.create 256
let last_line = last

let uses =
  let open Tast_iterator in
  let expr self (expression : Typedtree.expression) =
    (match expression.exp_desc with
     | Texp_ident (path, _, value) ->
       let name = Path.last path in
       let source = file expression.exp_loc and target = file value.val_loc in
       let target, places =
         if Filename.check_suffix target ".mli" then
           let path = Hashtbl.find_opt declared (target, line value.val_loc) in
           let target = Filename.chop_suffix target "i" in
           (match Option.bind path (fun path -> Hashtbl.find_opt by_path (target, path)) with
            | Some place -> target, [ place ]
            | None -> target, Hashtbl.find_all defined (target, name))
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
              (last_line expression.exp_loc) target first last name in
          Hashtbl.replace rows row (source, last_line expression.exp_loc, name)
        | [] | _ :: _ :: _ when in_root source && in_root target && not expression.exp_loc.loc_ghost
                                && (match path with Pident _ -> false | _ -> true) ->
          Hashtbl.replace unclear (source, last_line expression.exp_loc, name) ()
        | _ -> ())
     | _ -> ());
    default_iterator.expr self expression in
  { default_iterator with expr }

let () =
  List.iter (declarations.signature declarations) interfaces;
  List.iter (definitions.structure definitions) structures;
  List.iter (uses.structure uses) structures;
  let out = open_out calls in
  Hashtbl.fold (fun row place rows -> if Hashtbl.mem unclear place then rows else row :: rows) rows []
  |> List.sort compare
  |> List.iter (fun row -> output_string out (row ^ "\n"));
  close_out out;
  close_out (open_out methods);
  let out = open_out compiled in
  let starts line marks =
    let text = String.trim line in
    List.exists (fun mark ->
      String.starts_with ~prefix:("[@@@" ^ mark) text || String.starts_with ~prefix:("[%%" ^ mark) text) marks in
  let sources = files ".ml" root @ files ".mli" root in
  List.iter (fun source ->
    let path = String.sub source (String.length root + 1) (String.length source - String.length root - 1) in
    if not (String.starts_with ~prefix:"_build/" path) then begin
      let text = lines source in
      let left_out = Array.make (Array.length text) false and starting = ref [] in
      (* Lines count from 1; the marks at both ends belong to the branch. *)
      let close first last =
        let built = ref false in
        for number = first to last do
          built := !built || Hashtbl.mem at (path, number) || Hashtbl.mem declared (path, number)
        done;
        if not !built then Array.fill left_out (first - 1) (last - first + 1) true in
      Array.iteri (fun index line ->
        let number = index + 1 in
        if starts line [ "if" ] then starting := number :: !starting
        else match !starting with
          | first :: outer when starts line [ "el" ] -> close first number; starting := number :: outer
          | first :: outer when starts line [ "endif" ] -> close first number; starting := outer
          | _ -> ()) text;
      Array.iteri (fun index left_out ->
        if not left_out then Printf.fprintf out "%s\t%d\n" path (index + 1)) left_out
    end) sources;
  close_out out
