import Lean.Declaration
import Lean.Data.Json.Parser
import Std.Data.HashMap
import Std.Data.HashSet

open Lean

/-!
# The canonical form, as `qed-leanchecker-export` reads and writes it

`qed.canonical-export/v1` is specified in docs/export-format.md, "The canonical form", and
`qed.kernel-input/v1` in deploy/lean/export-input/README.md. This file is the reading and the writing of
`qed-leanchecker-export`, the export input of the counted kernel `lean-4.33.1` (ADR 0056,
decision 5). It reads lines with Lean's own JSON parser (`Lean.Json.parse`) and writes them with a
writer of its own. The export input of `qed-lean4lean` has a reader and a writer of its own, which
share no code with this file (decision 5, rule 2).

The reader accepts more than the canonical spelling (key order, white space, escapes). That is
safe because the kernel writes every unit back with `write` after it has added it, and exits
non-zero unless the bytes are the input's (rule 1): a line this reader reads otherwise than the
canonical form says fails there.
-/

namespace QedLeancheckerForm

/-- One declaration line of a unit. -/
inductive Decl where
  | defn (v : DefinitionVal)
  | thm (v : TheoremVal)
  | opaq (v : OpaqueVal)
  | block (types : Array InductiveVal) (ctors : Array ConstructorVal) (recs : Array RecursorVal)
  deriving Inhabited

/-- The constants a declaration line declares, in the order the line lists them. -/
def Decl.constants : Decl → Array ConstantInfo
  | .defn v => #[.defnInfo v]
  | .thm v => #[.thmInfo v]
  | .opaq v => #[.opaqueInfo v]
  | .block ts cs rs => ts.map .inductInfo ++ cs.map .ctorInfo ++ rs.map .recInfo

/-- The name a declaration line is known by: its constant, or a block's first type. -/
def Decl.name : Decl → Name
  | .defn v => v.name
  | .thm v => v.name
  | .opaq v => v.name
  | .block ts _ _ => ts[0]?.map (·.name) |>.getD .anonymous

/-- The recursor names of an inductive block, in the order the canonical form lists them: the
recursor of each type in the order of `all`, then the auxiliary recursors of nested occurrences,
`rec_1` to `rec_<numNested>` under the first type, as the kernel names them. -/
def recNames (types : Array InductiveVal) : Array Name := Id.run do
  let mut out := types.map (Name.str ·.name "rec")
  if let some t := types[0]? then
    for i in List.range t.numNested do
      out := out.push (Name.str t.name s!"rec_{i + 1}")
  return out

/-! ## Spelling -/

/-- A JSON string as the canonical form spells it (docs/export-format.md, "Spelling"; it is how
`Lean.Json.compress` spells it): `"` and `\` escaped as `\"` and `\\`, line feed and carriage
return as `\n` and `\r`, the other characters below U+0020 as `\u00xx` in lower case, and every
other character as itself. This is written here, not taken from `Lean.Json`, so that the writer
does not share code with the reader it checks. -/
def jsonString (s : String) : String :=
  let hex (n : Nat) : Char := Nat.digitChar n
  "\"" ++ s.foldl (init := "") (fun acc c =>
    if c == '"' then acc ++ "\\\""
    else if c == '\\' then acc ++ "\\\\"
    else if c.toNat == 0x0a then acc ++ "\\n"
    else if c.toNat == 0x0d then acc ++ "\\r"
    else if c.toNat < 0x20 then ((acc ++ "\\u00").push (hex (c.toNat / 16))).push (hex (c.toNat % 16))
    else acc.push c) ++ "\""

/-- Line 1 of every canonical export this kernel reads and writes: the format, and the Lean version
and commit this kernel was built with. A unit made for another toolchain fails to read. -/
def metaLine : String :=
  "{\"meta\":{\"exporter\":{\"name\":\"qed\",\"version\":\"qed.canonical-export/v1\"},\"format\":{\"version\":\"3.1.0\"},\"lean\":{\"githash\":" ++
    jsonString Lean.githash ++ ",\"version\":" ++ jsonString Lean.versionString ++ "}}}"

/-! ## Reading -/

structure Reader where
  names : Array Name := #[.anonymous]
  levels : Array Level := #[.zero]
  exprs : Array Expr := #[]
  decls : Array Decl := #[]

abbrev ReadM := StateT Reader (Except String)

private def ofExcept (what : String) : Except String α → ReadM α
  | .ok a => pure a
  | .error e => throw s!"{what}: {e}"

private def field (j : Json) (k : String) : ReadM Json :=
  ofExcept s!"field {k}" (j.getObjVal? k)

private def natOf (j : Json) (what : String) : ReadM Nat :=
  ofExcept what j.getNat?

private def natField (j : Json) (k : String) : ReadM Nat := do
  natOf (← field j k) s!"field {k}"

private def boolField (j : Json) (k : String) : ReadM Bool := do
  ofExcept s!"field {k}" (← field j k).getBool?

private def strField (j : Json) (k : String) : ReadM String := do
  ofExcept s!"field {k}" (← field j k).getStr?

private def arrField (j : Json) (k : String) : ReadM (Array Json) := do
  ofExcept s!"field {k}" (← field j k).getArr?

private def nameIdx (i : Nat) : ReadM Name := do
  match (← get).names[i]? with
  | some n => pure n
  | none => throw s!"name {i} is used before its line"

private def levelIdx (i : Nat) : ReadM Level := do
  match (← get).levels[i]? with
  | some l => pure l
  | none => throw s!"level {i} is used before its line"

private def exprIdx (i : Nat) : ReadM Expr := do
  match (← get).exprs[i]? with
  | some e => pure e
  | none => throw s!"expression {i} is used before its line"

private def nameField (j : Json) (k : String) : ReadM Name := do nameIdx (← natField j k)
private def levelField (j : Json) (k : String) : ReadM Level := do levelIdx (← natField j k)
private def exprField (j : Json) (k : String) : ReadM Expr := do exprIdx (← natField j k)

private def namesField (j : Json) (k : String) : ReadM (List Name) := do
  (← arrField j k).toList.mapM fun x => do nameIdx (← natOf x s!"field {k}")

/-- A natural number literal: decimal digits. -/
private def decimal (s : String) : ReadM Nat := do
  if s.isEmpty then throw "an empty natural number literal"
  s.foldl (init := pure 0) fun acc c => do
    unless c.isDigit do throw s!"natural number literal {s} has a character other than a digit"
    pure ((← acc) * 10 + (c.toNat - '0'.toNat))

private def binderInfo (j : Json) : ReadM BinderInfo := do
  match ← strField j "binderInfo" with
  | "default" => pure .default
  | "implicit" => pure .implicit
  | "strictImplicit" => pure .strictImplicit
  | "instImplicit" => pure .instImplicit
  | s => throw s!"binder info {s}"

private def hints (j : Json) : ReadM ReducibilityHints := do
  match ← field j "hints" with
  | .str "opaque" => pure .opaque
  | .str "abbrev" => pure .abbrev
  | h =>
    let n ← natField h "regular"
    unless n < UInt32.size do throw s!"reducibility height {n} is too large"
    pure (.regular n.toUInt32)

private def pushName (j : Json) (i : Nat) : ReadM Unit := do
  unless i == (← get).names.size do throw s!"name {i} is out of order"
  let n ← if let .ok s := j.getObjVal? "str" then do
      pure (Name.str (← nameField s "pre") (← strField s "str"))
    else if let .ok s := j.getObjVal? "num" then do
      pure (Name.num (← nameField s "pre") (← natField s "i"))
    else throw s!"name {i} is neither str nor num"
  modify fun r => { r with names := r.names.push n }

private def pushLevel (j : Json) (i : Nat) : ReadM Unit := do
  unless i == (← get).levels.size do throw s!"level {i} is out of order"
  let pair (k : String) : ReadM (Level × Level) := do
    match (← arrField j k) with
    | #[a, b] => pure ((← levelIdx (← natOf a k)), (← levelIdx (← natOf b k)))
    | _ => throw s!"level {i}: {k} needs two levels"
  let l ← if let .ok _ := j.getObjVal? "succ" then do pure (.succ (← levelField j "succ"))
    else if let .ok _ := j.getObjVal? "max" then do let (a, b) ← pair "max"; pure (.max a b)
    else if let .ok _ := j.getObjVal? "imax" then do let (a, b) ← pair "imax"; pure (.imax a b)
    else if let .ok _ := j.getObjVal? "param" then do pure (.param (← nameField j "param"))
    else throw s!"level {i} is none of succ, max, imax and param"
  modify fun r => { r with levels := r.levels.push l }

private def pushExpr (j : Json) (i : Nat) : ReadM Unit := do
  unless i == (← get).exprs.size do throw s!"expression {i} is out of order"
  let binder (o : Json) : ReadM (Name × Expr × Expr × BinderInfo) := do
    pure ((← nameField o "name"), (← exprField o "type"), (← exprField o "body"), (← binderInfo o))
  if (j.getObjVal? "mdata").isOk then throw s!"expression {i} is mdata, which the canonical form leaves out"
  let e ← if let .ok _ := j.getObjVal? "bvar" then do pure (.bvar (← natField j "bvar"))
    else if let .ok _ := j.getObjVal? "sort" then do pure (.sort (← levelField j "sort"))
    else if let .ok o := j.getObjVal? "const" then do
      let us ← (← arrField o "us").toList.mapM fun x => do levelIdx (← natOf x "us")
      pure (.const (← nameField o "name") us)
    else if let .ok o := j.getObjVal? "app" then do pure (.app (← exprField o "fn") (← exprField o "arg"))
    else if let .ok o := j.getObjVal? "lam" then do
      let (n, t, b, bi) ← binder o; pure (.lam n t b bi)
    else if let .ok o := j.getObjVal? "forallE" then do
      let (n, t, b, bi) ← binder o; pure (.forallE n t b bi)
    else if let .ok o := j.getObjVal? "letE" then do
      pure (.letE (← nameField o "name") (← exprField o "type") (← exprField o "value")
        (← exprField o "body") false)
    else if let .ok _ := j.getObjVal? "natVal" then do pure (.lit (.natVal (← decimal (← strField j "natVal"))))
    else if let .ok _ := j.getObjVal? "strVal" then do pure (.lit (.strVal (← strField j "strVal")))
    else if let .ok o := j.getObjVal? "proj" then do
      pure (.proj (← nameField o "typeName") (← natField o "idx") (← exprField o "struct"))
    else throw s!"expression {i} is of no kind the canonical form has"
  modify fun r => { r with exprs := r.exprs.push e }

private def constantVal (o : Json) : ReadM ConstantVal := do
  let name ← nameField o "name"
  let levelParams ← namesField o "levelParams"
  let type ← exprField o "type"
  return { name, levelParams, type }

private def notUnsafe (o : Json) (what : Name) : ReadM Unit := do
  if ← boolField o "isUnsafe" then throw s!"{what} is unsafe, which the export input does not check"

private def inductiveVal (o : Json) : ReadM InductiveVal := do
  let c ← constantVal o
  notUnsafe o c.name
  let numParams ← natField o "numParams"
  let numIndices ← natField o "numIndices"
  let all ← namesField o "all"
  let ctors ← namesField o "ctors"
  let numNested ← natField o "numNested"
  let isRec ← boolField o "isRec"
  let isReflexive ← boolField o "isReflexive"
  return { toConstantVal := c, numParams, numIndices, all, ctors, numNested, isRec, isUnsafe := false, isReflexive }

private def constructorVal (o : Json) : ReadM ConstructorVal := do
  let c ← constantVal o
  notUnsafe o c.name
  let induct ← nameField o "induct"
  let cidx ← natField o "cidx"
  let numParams ← natField o "numParams"
  let numFields ← natField o "numFields"
  return { toConstantVal := c, induct, cidx, numParams, numFields, isUnsafe := false }

private def recursorRule (r : Json) : ReadM RecursorRule := do
  let ctor ← nameField r "ctor"
  let nfields ← natField r "nfields"
  let rhs ← exprField r "rhs"
  return { ctor, nfields, rhs }

private def recursorVal (o : Json) : ReadM RecursorVal := do
  let c ← constantVal o
  notUnsafe o c.name
  let rules ← (← arrField o "rules").toList.mapM recursorRule
  let all ← namesField o "all"
  let numParams ← natField o "numParams"
  let numIndices ← natField o "numIndices"
  let numMotives ← natField o "numMotives"
  let numMinors ← natField o "numMinors"
  let k ← boolField o "k"
  return { toConstantVal := c, all, numParams, numIndices, numMotives, numMinors, rules, k, isUnsafe := false }

/-- What `Lean.Environment.replay` needs of a block before it may look its constants up: every
type's `all` is the block's types, every type's constructors are the block's constructors of that
type in the block's order, every recursor's `all` is the block's types, and the recursors are the
block's (`recNames`). Without it a missing constant would be `default` in the replay. -/
def checkBlock (ts : Array InductiveVal) (cs : Array ConstructorVal) (rs : Array RecursorVal) :
    Except String Unit := do
  let some t0 := ts[0]? | throw "an inductive block with no types"
  let typeNames := ts.toList.map (·.name)
  let mut owned : Array (Name × Name) := #[]
  for t in ts do
    unless t.all == typeNames do throw s!"{t.name}: its all is not the block's types"
    unless t.levelParams == t0.levelParams && t.numParams == t0.numParams && t.numNested == t0.numNested do
      throw s!"{t.name}: its universe parameters, parameters or nested count differ from {t0.name}'s"
    for c in t.ctors do owned := owned.push (c, t.name)
  unless cs.size == owned.size do throw s!"{t0.name}: the block's constructors are not its types'"
  for c in cs, o in owned do
    unless c.name == o.1 && c.induct == o.2 do
      throw s!"{t0.name}: constructor {c.name} is not the block's next constructor {o.1} of {o.2}"
  unless rs.map (·.name) == recNames ts do
    throw s!"{t0.name}: the block's recursors are not {recNames ts}"
  for r in rs do
    unless r.all == typeNames do throw s!"{r.name}: its all is not the block's types"

private def pushDecl (j : Json) : ReadM Unit := do
  let d ← if let .ok o := j.getObjVal? "def" then do
      let c ← constantVal o
      unless (← strField o "safety") == "safe" do
        throw s!"{c.name} is unsafe or partial, which the export input does not check"
      let value ← exprField o "value"
      let hints ← hints o
      let all ← namesField o "all"
      pure (Decl.defn { toConstantVal := c, value, hints, safety := .safe, all })
    else if let .ok o := j.getObjVal? "thm" then do
      let c ← constantVal o
      let value ← exprField o "value"
      let all ← namesField o "all"
      pure (Decl.thm { toConstantVal := c, value, all })
    else if let .ok o := j.getObjVal? "opaque" then do
      let c ← constantVal o
      notUnsafe o c.name
      let value ← exprField o "value"
      let all ← namesField o "all"
      pure (Decl.opaq { toConstantVal := c, value, isUnsafe := false, all })
    else if let .ok o := j.getObjVal? "inductive" then do
      let ts ← (← arrField o "types").mapM inductiveVal
      let cs ← (← arrField o "ctors").mapM constructorVal
      let rs ← (← arrField o "recs").mapM recursorVal
      ofExcept "inductive block" (checkBlock ts cs rs)
      pure (Decl.block ts cs rs)
    else if (j.getObjVal? "axiom").isOk || (j.getObjVal? "quot").isOk then
      throw "an axiom or quotient line, which the canonical form does not have"
    else throw "a line of no kind the canonical form has"
  modify fun r => { r with decls := r.decls.push d }

private def readLine (line : String) : ReadM Unit := do
  let j ← ofExcept "not JSON" (Json.parse line)
  if let .ok i := j.getObjVal? "in" then pushName j (← natOf i "in")
  else if let .ok i := j.getObjVal? "il" then pushLevel j (← natOf i "il")
  else if let .ok i := j.getObjVal? "ie" then pushExpr j (← natOf i "ie")
  else pushDecl j

/-- The declarations of one unit's lines, in their order. Line 1 must be `metaLine`. -/
def read (lines : Array String) : Except String (Array Decl) := do
  unless lines[0]? == some metaLine do
    throw s!"line 1 is not the meta line of qed.canonical-export/v1 for this kernel's Lean, {metaLine}"
  let mut r : Reader := {}
  let mut k := 1
  for line in lines.extract 1 lines.size do
    k := k + 1
    match (readLine line).run r with
    | .ok ((), r') => r := r'
    | .error e => throw s!"line {k}: {e}"
  if r.decls.isEmpty then throw "a unit with no declarations"
  return r.decls

/-! ## Writing -/

private def nats (ns : List Nat) : String :=
  "[" ++ ",".intercalate (ns.map toString) ++ "]"

private def bool (b : Bool) : String := if b then "true" else "false"

structure Writer where
  names : Std.HashMap Name Nat := {}
  levels : Std.HashMap Level Nat := {}
  exprs : Std.HashMap ExprStructEq Nat := {}
  nextName : Nat := 1
  nextLevel : Nat := 1
  nextExpr : Nat := 0
  out : Array String := #[]

abbrev WriteM := StateT Writer (Except String)

private def emit (line : String) : WriteM Unit :=
  modify fun w => { w with out := w.out.push line }

partial def wName (n : Name) : WriteM Nat := do
  if n.isAnonymous then return 0
  if let some i := (← get).names[n]? then return i
  let line ← match n with
    | .str p s => do
      let pi ← wName p
      pure fun i => "{\"in\":" ++ toString i ++ ",\"str\":{\"pre\":" ++ toString pi ++ ",\"str\":" ++ jsonString s ++ "}}"
    | .num p k => do
      let pi ← wName p
      pure fun i => "{\"in\":" ++ toString i ++ ",\"num\":{\"i\":" ++ toString k ++ ",\"pre\":" ++ toString pi ++ "}}"
    | .anonymous => pure fun _ => ""
  let i := (← get).nextName
  modify fun w => { w with names := w.names.insert n i, nextName := i + 1 }
  emit (line i)
  return i

partial def wLevel (l : Level) : WriteM Nat := do
  if l matches .zero then return 0
  if let some i := (← get).levels[l]? then return i
  let line ← match l with
    | .succ a => do
      let a ← wLevel a
      pure fun i => "{\"il\":" ++ toString i ++ ",\"succ\":" ++ toString a ++ "}"
    | .max a b => do
      let a ← wLevel a; let b ← wLevel b
      pure fun i => "{\"il\":" ++ toString i ++ ",\"max\":" ++ nats [a, b] ++ "}"
    | .imax a b => do
      let a ← wLevel a; let b ← wLevel b
      pure fun i => "{\"il\":" ++ toString i ++ ",\"imax\":" ++ nats [a, b] ++ "}"
    | .param n => do
      let n ← wName n
      pure fun i => "{\"il\":" ++ toString i ++ ",\"param\":" ++ toString n ++ "}"
    | .zero => pure fun _ => ""
    | .mvar _ => throw "a universe metavariable, which the canonical form does not have"
  let i := (← get).nextLevel
  modify fun w => { w with levels := w.levels.insert l i, nextLevel := i + 1 }
  emit (line i)
  return i

private def binderInfoString : BinderInfo → String
  | .default => "\"default\""
  | .implicit => "\"implicit\""
  | .strictImplicit => "\"strictImplicit\""
  | .instImplicit => "\"instImplicit\""

partial def wExpr (e : Expr) : WriteM Nat := do
  if let some i := (← get).exprs[ExprStructEq.mk e]? then return i
  let ie (i : Nat) := "\"ie\":" ++ toString i
  let line : Nat → String ← match e with
    | .bvar k => pure fun i => "{\"bvar\":" ++ toString k ++ "," ++ ie i ++ "}"
    | .sort u => do
      let u ← wLevel u
      pure fun i => "{" ++ ie i ++ ",\"sort\":" ++ toString u ++ "}"
    | .const n us => do
      let n ← wName n
      let us ← us.mapM wLevel
      pure fun i => "{\"const\":{\"name\":" ++ toString n ++ ",\"us\":" ++ nats us ++ "}," ++ ie i ++ "}"
    | .app f a => do
      let f ← wExpr f; let a ← wExpr a
      pure fun i => "{\"app\":{\"arg\":" ++ toString a ++ ",\"fn\":" ++ toString f ++ "}," ++ ie i ++ "}"
    | .lam n t b bi => do
      let n ← wName n; let t ← wExpr t; let b ← wExpr b
      pure fun i => "{" ++ ie i ++ ",\"lam\":{\"binderInfo\":" ++ binderInfoString bi ++ ",\"body\":" ++
        toString b ++ ",\"name\":" ++ toString n ++ ",\"type\":" ++ toString t ++ "}}"
    | .forallE n t b bi => do
      let n ← wName n; let t ← wExpr t; let b ← wExpr b
      pure fun i => "{\"forallE\":{\"binderInfo\":" ++ binderInfoString bi ++ ",\"body\":" ++
        toString b ++ ",\"name\":" ++ toString n ++ ",\"type\":" ++ toString t ++ "}," ++ ie i ++ "}"
    | .letE n t v b _ => do
      let n ← wName n; let t ← wExpr t; let v ← wExpr v; let b ← wExpr b
      pure fun i => "{" ++ ie i ++ ",\"letE\":{\"body\":" ++ toString b ++ ",\"name\":" ++ toString n ++
        ",\"nondep\":false,\"type\":" ++ toString t ++ ",\"value\":" ++ toString v ++ "}}"
    | .lit (.natVal k) => pure fun i => "{" ++ ie i ++ ",\"natVal\":\"" ++ toString k ++ "\"}"
    | .lit (.strVal s) => pure fun i => "{" ++ ie i ++ ",\"strVal\":" ++ jsonString s ++ "}"
    | .proj tn k s => do
      let tn ← wName tn; let s ← wExpr s
      pure fun i => "{" ++ ie i ++ ",\"proj\":{\"idx\":" ++ toString k ++ ",\"struct\":" ++ toString s ++
        ",\"typeName\":" ++ toString tn ++ "}}"
    | .mdata .. => throw "mdata, which the canonical form leaves out"
    | .fvar .. | .mvar .. => throw "a free variable or a metavariable, which the canonical form does not have"
  let i := (← get).nextExpr
  modify fun w => { w with exprs := w.exprs.insert (ExprStructEq.mk e) i, nextExpr := i + 1 }
  emit (line i)
  return i

private def wNames (ns : List Name) : WriteM String := do
  return nats (← ns.mapM wName)

private def hintsString : ReducibilityHints → String
  | .opaque => "\"opaque\""
  | .abbrev => "\"abbrev\""
  | .regular h => "{\"regular\":" ++ toString h.toNat ++ "}"

private def safetyString : DefinitionSafety → String
  | .safe => "\"safe\""
  | .unsafe => "\"unsafe\""
  | .partial => "\"partial\""

/-- The lines of one declaration line's walk: each name, level and expression at its first use,
then the declaration line (docs/export-format.md, "The canonical form"). -/
def wDecl : Decl → WriteM Unit
  | .defn v => do
    let n ← wName v.name; let ps ← wNames v.levelParams; let t ← wExpr v.type; let x ← wExpr v.value
    let all ← wNames v.all
    emit <| "{\"def\":{\"all\":" ++ all ++ ",\"hints\":" ++ hintsString v.hints ++ ",\"levelParams\":" ++ ps ++
      ",\"name\":" ++ toString n ++ ",\"safety\":" ++ safetyString v.safety ++ ",\"type\":" ++ toString t ++
      ",\"value\":" ++ toString x ++ "}}"
  | .thm v => do
    let n ← wName v.name; let ps ← wNames v.levelParams; let t ← wExpr v.type; let x ← wExpr v.value
    let all ← wNames v.all
    emit <| "{\"thm\":{\"all\":" ++ all ++ ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ toString n ++
      ",\"type\":" ++ toString t ++ ",\"value\":" ++ toString x ++ "}}"
  | .opaq v => do
    let n ← wName v.name; let ps ← wNames v.levelParams; let t ← wExpr v.type; let x ← wExpr v.value
    let all ← wNames v.all
    emit <| "{\"opaque\":{\"all\":" ++ all ++ ",\"isUnsafe\":" ++ bool v.isUnsafe ++ ",\"levelParams\":" ++ ps ++
      ",\"name\":" ++ toString n ++ ",\"type\":" ++ toString t ++ ",\"value\":" ++ toString x ++ "}}"
  | .block ts cs rs => do
    let mut types : Array String := #[]
    for v in ts do
      let n ← wName v.name; let ps ← wNames v.levelParams; let t ← wExpr v.type
      let all ← wNames v.all; let ctors ← wNames v.ctors
      types := types.push <| "{\"all\":" ++ all ++ ",\"ctors\":" ++ ctors ++ ",\"isRec\":" ++ bool v.isRec ++
        ",\"isReflexive\":" ++ bool v.isReflexive ++ ",\"isUnsafe\":" ++ bool v.isUnsafe ++
        ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ toString n ++ ",\"numIndices\":" ++ toString v.numIndices ++
        ",\"numNested\":" ++ toString v.numNested ++ ",\"numParams\":" ++ toString v.numParams ++
        ",\"type\":" ++ toString t ++ "}"
    let mut ctors : Array String := #[]
    for v in cs do
      let n ← wName v.name; let ps ← wNames v.levelParams; let t ← wExpr v.type; let ind ← wName v.induct
      ctors := ctors.push <| "{\"cidx\":" ++ toString v.cidx ++ ",\"induct\":" ++ toString ind ++
        ",\"isUnsafe\":" ++ bool v.isUnsafe ++ ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ toString n ++
        ",\"numFields\":" ++ toString v.numFields ++ ",\"numParams\":" ++ toString v.numParams ++
        ",\"type\":" ++ toString t ++ "}"
    let mut recs : Array String := #[]
    for v in rs do
      let n ← wName v.name; let ps ← wNames v.levelParams; let t ← wExpr v.type; let all ← wNames v.all
      let mut rules : Array String := #[]
      for r in v.rules do
        let c ← wName r.ctor; let rhs ← wExpr r.rhs
        rules := rules.push <| "{\"ctor\":" ++ toString c ++ ",\"nfields\":" ++ toString r.nfields ++
          ",\"rhs\":" ++ toString rhs ++ "}"
      recs := recs.push <| "{\"all\":" ++ all ++ ",\"isUnsafe\":" ++ bool v.isUnsafe ++ ",\"k\":" ++ bool v.k ++
        ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ toString n ++ ",\"numIndices\":" ++ toString v.numIndices ++
        ",\"numMinors\":" ++ toString v.numMinors ++ ",\"numMotives\":" ++ toString v.numMotives ++
        ",\"numParams\":" ++ toString v.numParams ++ ",\"rules\":[" ++ ",".intercalate rules.toList ++
        "],\"type\":" ++ toString t ++ "}"
    emit <| "{\"inductive\":{\"ctors\":[" ++ ",".intercalate ctors.toList ++ "],\"recs\":[" ++
      ",".intercalate recs.toList ++ "],\"types\":[" ++ ",".intercalate types.toList ++ "]}}"

/-- One unit's lines, in the canonical form: `metaLine`, then each declaration's walk. -/
def write (decls : Array Decl) : Except String (Array String) := do
  let ((), w) ← (decls.forM wDecl).run { out := #[metaLine] }
  return w.out

/-! ## The kernel input -/

/-- One unit of a kernel input. -/
structure Part where
  /-- `entries` or `submission`. -/
  kind : String
  /-- The ordinals of the unit's declaration lines that are marked as copies. -/
  copies : Array Nat
  lines : Array String

structure Input where
  imports : Array Name
  parts : Array Part

private def moduleName (j : Json) : Except String Name := do
  let comps ← j.getArr?
  if comps.isEmpty then throw "a module name with no components"
  comps.foldlM (init := Name.anonymous) fun n c => do
    let s ← c.getStr?
    if s.isEmpty then throw "an empty module name component"
    pure (Name.str n s)

private def moduleParts : Name → List String
  | .str p s => moduleParts p ++ [s]
  | _ => []

private def moduleString (n : Name) : String :=
  "[" ++ ",".intercalate ((moduleParts n).map jsonString) ++ "]"

/-- The header line the kernel input must have, for `imports` and `units`. -/
def headerLine (imports : Array Name) (units : Nat) : String :=
  "{\"format\":\"qed.kernel-input/v1\",\"imports\":[" ++ ",".intercalate (imports.toList.map moduleString) ++
    "],\"units\":" ++ toString units ++ "}"

/-- The header line of a unit. -/
def partLine (kind : String) (copies : Array Nat) (lines : Nat) : String :=
  "{\"copies\":" ++ nats copies.toList ++ ",\"form\":\"qed.canonical-export/v1\",\"kind\":" ++ jsonString kind ++
    ",\"lines\":" ++ toString lines ++ "}"

/-- The kernel input's lines: its header, then each unit's header and lines. The units holding
entries come first, then one or more units of the submission, one for each registry entry it would
give. Each header must be spelled as `headerLine` and `partLine` spell it. -/
def readInput (lines : Array String) : Except String Input := do
  let some first := lines[0]? | throw "an empty kernel input"
  let h ← Json.parse first
  unless (← (← h.getObjVal? "format").getStr?) == "qed.kernel-input/v1" do throw "not qed.kernel-input/v1"
  let imports ← (← (← h.getObjVal? "imports").getArr?).mapM moduleName
  let units ← (← h.getObjVal? "units").getNat?
  unless headerLine imports units == first do throw "the header is not in its canonical spelling"
  unless units < lines.size do throw "the header names more units than the input has lines"
  let mut at_ := 1
  let mut parts : Array Part := #[]
  for k in List.range units do
    let some l := lines[at_]? | throw s!"unit {k + 1} has no header"
    let u ← Json.parse l
    unless (← (← u.getObjVal? "form").getStr?) == "qed.canonical-export/v1" do
      throw s!"unit {k + 1} is not in qed.canonical-export/v1"
    let kind ← (← u.getObjVal? "kind").getStr?
    unless kind == "entries" || kind == "submission" do throw s!"unit {k + 1} is {kind}, which no unit is"
    if kind == "entries" && parts.any (·.kind == "submission") then
      throw s!"unit {k + 1} holds entries after a submission unit"
    if k + 1 == units && kind != "submission" then throw s!"unit {k + 1}, the last, is no submission unit"
    let copies ← (← (← u.getObjVal? "copies").getArr?).mapM (·.getNat?)
    let n ← (← u.getObjVal? "lines").getNat?
    unless partLine kind copies n == l do throw s!"the header of unit {k + 1} is not in its canonical spelling"
    unless at_ + 1 + n ≤ lines.size do throw s!"unit {k + 1} has fewer lines than its header says"
    parts := parts.push { kind, copies, lines := lines.extract (at_ + 1) (at_ + 1 + n) }
    at_ := at_ + 1 + n
  unless at_ == lines.size do throw "the input has lines after its last unit"
  if parts.isEmpty then throw "an input with no units"
  return { imports, parts }

/-- The input's bytes as lines: UTF-8, each line ended by a line feed. -/
partial def splitLines (bytes : ByteArray) : Except String (Array String) :=
  go 0 0 #[]
where
  go (i start : Nat) (out : Array String) : Except String (Array String) :=
    if i < bytes.size then
      if bytes.get! i == 10 then
        match String.fromUTF8? (bytes.extract start i) with
        | some s => go (i + 1) (i + 1) (out.push s)
        | none => .error s!"line {out.size + 1} is not UTF-8"
      else go (i + 1) start out
    else if start == bytes.size then .ok out
    else .error "the input does not end with a line feed"

end QedLeancheckerForm
