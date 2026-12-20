/-
qed-index: the library index of ADR 0057 (decision 2, Work 2), the search data `find_lemmas` and
`find_imports` answer from.

  qed-index OUT MODULE...

It imports the given modules of a pinned library image, with their environment extensions, and
writes OUT: one JSON line that names the format and the Lean build, then for each given module, in
the order given:

- a `module` line: the module, its direct imports as its `.olean` records them, the number of
  constants it declares and the tokens it adds to the parser;
- a `decl` line for each declaration a proof can name: its name, kind, type and signature as Lean
  prints them, the key path of its conclusion and of each side of an `=` or `↔`, the constants of
  its statement, its explicit binders and hypotheses, the axioms its closure rests on, its
  instance, `simp` and deprecation attributes, and for a theorem the theorems its proof cites;
- a `syntax` line for each parser the module adds to a category, such as a tactic or a notation,
  with the tokens its definition names;
- an `end` line with how many lines of each kind it wrote and how many constants it left out, and
  why.

What it leaves out: names with a part that starts with `_` (private and internal names), the
names Lean generates for its own bookkeeping (the rule of `qed_core::listing::auxiliary`, which
the reader applies again), and every constant whose axioms include `sorryAx`. A constant whose
axioms go beyond `propext`, `Classical.choice` and `Quot.sound` is written with its axioms, which
mark it.

Keys are computed by Lean from the elaborated types, with Lean's own reducible unfolding
(`DiscrTree.reduceDT`, as `exact?` keys a lemma), in the format of `qed_core::search::keys`
(docs/library-index.md): in preorder, one key for each constant with its number of explicit
arguments, `*` for a bound variable of the statement and for any application of one, numerals as
literals, `→` for an implication, `◾` for anything else. Instance and implicit arguments are left
out, since printed text does not show them.

This program loads a library image that QED built from pinned sources and takes as given (ADR
0058). It runs in a step sandbox with no submitted input, and loads the environment extensions,
which runs the initializers the library registered. What it writes is search data: no verdict,
listing or attestation reads it, and QED's reader bounds every line and module it reads.

deploy/lean/build-index.sh builds this file for Lean v4.33.1.
-/
import Lean

open Lean Meta

namespace QedIndex

/-- The format this writes. -/
def formatName : String := "qed.library-index/v1"

/-- The most bytes a line may have. QED's reader refuses a line over 1 MiB; a line that would be
longer is written again without its printed texts, keys and citations, and marked `truncated`. -/
def maxLineBytes : Nat := 1000000

/-- A printed type or signature longer than this is left out of its line. -/
def maxTextBytes : Nat := 262144

/-- A key path longer than this is left out: the statement is too large to match. -/
def maxKeys : Nat := 4096

/-- The most theorems a line names as cited, and tokens a syntax line names. -/
def maxCites : Nat := 4096
def maxTokens : Nat := 64

/-- The last name parts Lean gives its generated constants, as `qed_core::listing::AUXILIARY_LAST`
and `AUXILIARY_NUMBERED` list them. -/
def auxLast : List String :=
  ["rec", "recOn", "casesOn", "below", "brecOn", "binductionOn", "ibelow", "noConfusion",
   "noConfusionType", "injEq", "inj", "sizeOf_spec", "eq_def", "eq_unfold", "ind", "mk"]
def auxNumbered : List String := ["eq_", "match_", "proof_"]

/-- Further last name parts of constants Lean v4.33 generates for an inductive type, which
`listing::auxiliary` does not list: the index leaves them out too, and counts them as auxiliary. -/
def auxIndexOnly : List String := ["ctorIdx", "ctorElim", "ctorElimType", "toCtorIdx"]

def kindOf : ConstantInfo → String
  | .axiomInfo _ => "axiom"
  | .defnInfo _ => "definition"
  | .thmInfo _ => "theorem"
  | .opaqueInfo _ => "opaque"
  | .quotInfo _ => "quot"
  | .inductInfo _ => "inductive"
  | .ctorInfo _ => "constructor"
  | .recInfo _ => "recursor"

/-- Whether a last name part is `eq_N`, `match_N` or `proof_N`. -/
def numbered (last : String) : Bool :=
  auxNumbered.any fun p =>
    last.startsWith p &&
      (let rest := last.toList.drop p.length
       !rest.isEmpty && rest.all Char.isDigit)

/-- `qed_core::listing::auxiliary`, on the name as Lean prints it: names Lean generates for its own
bookkeeping, which a proof does not name. -/
def auxiliary (name : String) (kind : String) : Bool :=
  if kind == "axiom" then false
  else
    let parts := name.splitOn "."
    let isTheorem := kind == "theorem"
    let generated := match parts.getLast? with
      | some last => auxLast.contains last || numbered last || auxIndexOnly.contains last
      | none => false
    parts.any (fun p => p.startsWith "_" || p.startsWith "«_" || (p.startsWith "«" && !isTheorem))
      || generated

/-- Strings, sorted and without repeats. -/
def sortDedup (xs : Array String) : Array String := Id.run do
  let sorted := xs.qsort (· < ·)
  let mut out : Array String := #[]
  for x in sorted do
    if out.back? != some x then
      out := out.push x
  return out

/-- Each element once, where it first occurs. A module's header can import `Init` twice (once for
each phase), and the module graph names an import once. -/
def keepFirst (xs : Array String) : Array String := Id.run do
  let mut seen : Std.HashSet String := {}
  let mut out := #[]
  for x in xs do
    if !seen.contains x then
      seen := seen.insert x
      out := out.push x
  return out

/-- A numeral: a raw literal, `OfNat.ofNat _ n _`, `Nat.zero` or `Nat.succ` of a numeral. -/
partial def natLit? (e : Expr) : Option Nat :=
  match e.consumeMData with
  | .lit (.natVal n) => some n
  | e =>
    match e.getAppFn with
    | .const n _ =>
      if n == ``OfNat.ofNat && e.getAppNumArgs == 3 then natLit? (e.getArg! 1)
      else if n == ``Nat.zero && e.getAppNumArgs == 0 then some 0
      else if n == ``Nat.succ && e.getAppNumArgs == 1 then (natLit? e.appArg!).map (· + 1)
      else none
    | _ => none

/-- The explicit arguments of an application, in order. An argument past the parameters
`getFunInfoNArgs` reports counts as explicit. -/
def explicitArgs (e : Expr) : MetaM (Array Expr) := do
  let args := e.getAppArgs
  let info ← getFunInfoNArgs e.getAppFn args.size
  let mut out : Array Expr := #[]
  for i in [0:args.size] do
    let explicit := match info.paramInfo[i]? with
      | some p => p.binderInfo.isExplicit
      | none => true
    if explicit then
      out := out.push args[i]!
  return out

/-- A key path: its keys in preorder and the constants they name, or `none` past `maxKeys`. -/
structure Path where
  keys : Array String
  constants : Array String

/-- The key path of `e`, with Lean's reducible unfolding at each node (`DiscrTree.reduceDT`). It
runs with an explicit stack, so a deep term does not deepen Lean's. -/
def pathOf (e : Expr) : MetaM (Option Path) := withReducible do
  let mut todo : Array (Expr × Bool) := #[(e, true)]
  let mut keys : Array String := #[]
  let mut consts : Array String := #[]
  let mut over := false
  while !todo.isEmpty && !over do
    if keys.size ≥ maxKeys then
      over := true
    else
      let (x, root) := todo.back!
      todo := todo.pop
      let x ← DiscrTree.reduceDT x root
      match natLit? x with
      | some n => keys := keys.push s!"n{n}"
      | none =>
        match x.getAppFn with
        | .lit (.strVal s) => keys := keys.push ("s" ++ (toJson s).compress)
        | .lit (.natVal n) => keys := keys.push s!"n{n}"
        | .const c _ =>
          let args ← explicitArgs x
          keys := keys.push s!"c{args.size}:{c}"
          consts := consts.push c.toString
          for a in args.reverse do
            todo := todo.push (a, false)
        | .proj s i a =>
          let args ← explicitArgs x
          keys := keys.push s!"p{args.size}:{i}:{s}"
          for y in args.reverse do
            todo := todo.push (y, false)
          todo := todo.push (a, false)
        | .mvar _ => keys := keys.push "*"
        | .fvar _ => keys := keys.push "*"
        | .forallE _ d b _ =>
          if x.isApp || b.hasLooseBVars then
            keys := keys.push "◾"
          else
            keys := keys.push "→"
            todo := todo.push (b, false)
            todo := todo.push (d, false)
        | _ => keys := keys.push "◾"
  if over then
    return none
  return some { keys, constants := sortDedup consts }

def headOf (p : Path) : Json :=
  match p.keys[0]? with
  | some k =>
    if k.startsWith "c" then
      match k.splitOn ":" with
      | _ :: rest => Json.str (":".intercalate rest)
      | [] => Json.null
    else Json.null
  | none => Json.null

def pathJson : Option Path → Json
  | some p => Json.mkObj [("head", headOf p), ("keys", toJson p.keys),
      ("constants", toJson p.constants)]
  | none => Json.null

/-- What Lean's types say of a declaration: its conclusion's path, each side of an `=` or `↔`,
the constants of its statement, and its explicit binders and hypotheses. `none` for a declaration
whose conclusion is no proposition and that is no instance: nothing applies it to a goal. -/
structure Shape where
  conclusion : Option Path
  relation : Option String
  lhs : Option Path
  rhs : Option Path
  constants : Array String
  explicitBinders : Nat
  explicitHypotheses : Nat
  /-- The head constant of the conclusion before any unfolding: an instance's class. -/
  rawHead : Option Name

def shapeOf (ci : ConstantInfo) (isInstance : Bool) : MetaM (Option Shape) := withReducible do
  let (xs, bis, concl) ← forallMetaTelescopeReducing ci.type
  let concl ← instantiateMVars concl
  if !(← isProp concl) && !isInstance then
    return none
  let conclusion ← pathOf concl
  let reduced ← DiscrTree.reduceDT concl true
  let (relation, sides) := match reduced.eq?, reduced.iff? with
    | some (_, l, r), _ => (some "eq", some (l, r))
    | none, some (l, r) => (some "iff", some (l, r))
    | none, none => (none, none)
  let (lhs, rhs) ← match sides with
    | some (l, r) => do pure (← pathOf l, ← pathOf r)
    | none => pure (none, none)
  let mut constants : Array String := conclusion.map (·.constants) |>.getD #[]
  let mut explicitBinders := 0
  let mut explicitHypotheses := 0
  for x in xs, bi in bis do
    let t ← instantiateMVars (← inferType x)
    if bi.isExplicit then
      explicitBinders := explicitBinders + 1
      if (← isProp t) then
        explicitHypotheses := explicitHypotheses + 1
    if let some p ← pathOf t then
      constants := constants ++ p.constants
  return some {
    conclusion, relation, lhs, rhs, constants := sortDedup constants, explicitBinders,
    explicitHypotheses, rawHead := concl.getAppFn.constName? }

/-- Whether a proof can name `n`: no part starts with `_`, and it is no name Lean generates. -/
def nameable (env : Environment) (n : Name) : Bool :=
  !n.isInternal &&
    match env.find? n with
    | some ci => !auxiliary n.toString (kindOf ci)
    | none => false

/-- The theorems a theorem's proof cites that its type does not name. A constant the proof
reaches through a name it cannot cite, declared in the same module (a `proof_N`, an `_auxLemma`),
is read through: its own citations count as the theorem's. -/
def citesOf (env : Environment) (ci : ConstantInfo) (modIdx : Nat) : Array String := Id.run do
  let .thmInfo v := ci | return #[]
  let inType := v.type.getUsedConstantsAsSet
  let mut todo : Array Name := v.value.getUsedConstants
  let mut seen : NameHashSet := {}
  let mut out : Array String := #[]
  let mut steps := 0
  while !todo.isEmpty && out.size < maxCites && steps < 100000 do
    steps := steps + 1
    let n := todo.back!
    todo := todo.pop
    if !seen.contains n then
      seen := seen.insert n
      if nameable env n then
        if !inType.contains n then
          if let some (.thmInfo _) := env.find? n then
            out := out.push n.toString
      else
        let same := match env.getModuleIdxFor? n with
          | some i => i.toNat == modIdx
          | none => false
        if same then
          match env.find? n with
          | some (.thmInfo w) => todo := todo ++ w.value.getUsedConstants
          | some (.defnInfo w) => todo := todo ++ w.value.getUsedConstants
          | _ => pure ()
  return sortDedup out

/-- The tokens a parser's definition names: the string of each `symbol`, `nonReservedSymbol` and
`unicodeSymbol` in its value, in preorder. -/
def tokensOf (env : Environment) (decl : Name) : Array String := Id.run do
  let some ci := env.find? decl | return #[]
  let some value := ci.value? (allowOpaque := true) | return #[]
  let mut todo : Array Expr := #[value]
  let mut out : Array String := #[]
  let mut steps := 0
  while !todo.isEmpty && out.size < maxTokens && steps < 100000 do
    steps := steps + 1
    let e := todo.back!
    todo := todo.pop
    match e with
    | .app .. =>
      let fn := e.getAppFn
      let args : Array Expr := e.getAppArgs
      let first : Option Expr := args[0]?
      let symbol := match fn.constName? with
        | some (.str _ s) => s == "symbol" || s == "nonReservedSymbol" || s == "unicodeSymbol"
        | _ => false
      match symbol, first with
      | true, some (.lit (.strVal s)) =>
        let t := s.trim
        if !t.isEmpty && !out.contains t then
          out := out.push t
      | _, _ =>
        for a in args.reverse do
          todo := todo.push a
        todo := todo.push fn
    | .lam _ t b _ => todo := (todo.push b).push t
    | .letE _ t v b _ => todo := ((todo.push b).push v).push t
    | .mdata _ b => todo := todo.push b
    | _ => pure ()
  return out

/-- Run `x` on `env`, with a fresh state and its own heartbeats. -/
def runMeta (env : Environment) (x : MetaM α) : IO (Except String α) := do
  let ctx : Core.Context := {
    fileName := "<qed-index>", fileMap := default, options := {},
    maxHeartbeats := 400000 * 1000, maxRecDepth := 2000 }
  let s : Core.State := { env }
  try
    let (a, _, _) ← x.toIO ctx s
    return .ok a
  catch e =>
    return .error (toString e)

def textOf (f : Format) : Option String :=
  let s := f.pretty 120
  if s.utf8ByteSize > maxTextBytes then none else some s

def optJson [ToJson α] : Option α → Json
  | some a => toJson a
  | none => Json.null

/-- What one declaration's line says. -/
structure Facts where
  type : Option String := none
  signature : Option String := none
  shape : Option Shape := none
  axioms : Array String := #[]
  errors : Array String := #[]

def declLine (env : Environment) (ci : ConstantInfo) (f : Facts) (cites : Array String)
    (truncated : Bool) : Json :=
  let n := ci.name
  let inst := (Meta.instanceExtension.getState env).instanceNames.find? n
  let simps := Meta.simpExtension.getState env
  let isSimp := simps.isLemma (.decl n) || simps.isLemma (.decl n (inv := true))
  let deprecated := match Linter.deprecatedAttr.getParam? env n with
    | some d => Json.mkObj [("replacement", optJson (d.newName?.map (·.toString)))]
    | none => Json.null
  let shape := if truncated then none else f.shape
  let instJson := match inst with
    | some e => Json.mkObj [
        ("class", optJson (f.shape.bind (·.rawHead) |>.map (·.toString))),
        ("priority", toJson e.priority)]
    | none => Json.null
  Json.mkObj [("decl", Json.mkObj [
    ("name", Json.str n.toString),
    ("kind", Json.str (kindOf ci)),
    ("type", if truncated then Json.null else optJson f.type),
    ("signature", if truncated then Json.null else optJson f.signature),
    ("conclusion", match shape with | some s => pathJson s.conclusion | none => Json.null),
    ("relation", optJson (shape.bind (·.relation))),
    ("lhs", match shape with | some s => pathJson s.lhs | none => Json.null),
    ("rhs", match shape with | some s => pathJson s.rhs | none => Json.null),
    ("constants", toJson (shape.map (·.constants) |>.getD #[])),
    ("explicit_binders", optJson (shape.map (·.explicitBinders))),
    ("explicit_hypotheses", optJson (shape.map (·.explicitHypotheses))),
    ("axioms", toJson f.axioms),
    ("instance", instJson),
    ("simp", toJson isSimp),
    ("deprecated", deprecated),
    ("cites", toJson (if truncated then #[] else cites)),
    ("truncated", toJson truncated),
    ("errors", toJson f.errors)])]

/-- Index module `m` of `env` into `h`. -/
def indexModule (h : IO.FS.Handle) (env : Environment) (m : Name) : IO Unit := do
  let some idx := env.getModuleIdx? m
    | throw <| IO.userError s!"{m} is not a module of the environment it was imported into"
  let some d := env.header.moduleData[idx.toNat]?
    | throw <| IO.userError s!"{m} has no module data"
  if d.constNames.size != d.constants.size then
    throw <| IO.userError s!"{m}: {d.constNames.size} names but {d.constants.size} constants"
  -- The module's syntax: tokens it adds, and parsers it adds to a category.
  let mut tokens : Array String := #[]
  let mut parsers : Array Json := #[]
  for e in Parser.parserExtension.ext.getModuleEntries env idx do
    let (scope, o) : Option Name × Parser.ParserExtension.OLeanEntry := match e with
      | .global o => (none, o)
      | .«scoped» ns o => (some ns, o)
    match o with
    | .token t => tokens := tokens.push t
    | .parser cat decl prio =>
      parsers := parsers.push <| Json.mkObj [("syntax", Json.mkObj [
        ("name", Json.str decl.toString),
        ("category", Json.str cat.toString),
        ("priority", toJson prio),
        ("scope", optJson (scope.map (·.toString))),
        ("tokens", toJson (tokensOf env decl))])]
    | _ => pure ()
  h.putStrLn <| (Json.mkObj [("module", Json.mkObj [
    ("name", Json.str m.toString),
    ("imports", toJson (keepFirst (d.imports.map (·.module.toString)))),
    ("constants", toJson d.constNames.size),
    ("tokens", toJson (sortDedup tokens))])]).compress
  let mut written := 0
  let mut internal := 0
  let mut aux := 0
  let mut sorryCount := 0
  let mut truncatedCount := 0
  let mut errored := 0
  for ci in d.constants do
    let n := ci.name
    let kind := kindOf ci
    if n.isInternal then
      internal := internal + 1
    else if auxiliary n.toString kind then
      aux := aux + 1
    else
      let isInstance := (Meta.instanceExtension.getState env).instanceNames.contains n
      let r ← runMeta env do
        let axioms := (← collectAxioms n).map (·.toString)
        if axioms.contains "sorryAx" then
          return none
        let mut f : Facts := { axioms := sortDedup axioms }
        try
          f := { f with type := textOf (← PrettyPrinter.ppExpr ci.type) }
        catch e => f := { f with errors := f.errors.push s!"type: {← e.toMessageData.toString}" }
        try
          f := { f with signature := textOf (← PrettyPrinter.ppSignature n).fmt }
        catch e =>
          f := { f with errors := f.errors.push s!"signature: {← e.toMessageData.toString}" }
        try
          f := { f with shape := ← shapeOf ci isInstance }
        catch e => f := { f with errors := f.errors.push s!"keys: {← e.toMessageData.toString}" }
        return some f
      let facts? : Option Facts := match r with
        | .ok f => f
        | .error e => some { errors := #[s!"axioms: {e}"] }
      match facts? with
      | none => sorryCount := sorryCount + 1
      | some f =>
        if !f.errors.isEmpty then
          errored := errored + 1
        let cites := citesOf env ci idx.toNat
        let mut line := (declLine env ci f cites false).compress
        if line.utf8ByteSize > maxLineBytes then
          line := (declLine env ci f cites true).compress
          truncatedCount := truncatedCount + 1
        h.putStrLn line
        written := written + 1
  for p in parsers do
    h.putStrLn p.compress
  h.putStrLn <| (Json.mkObj [("end", Json.mkObj [
    ("module", Json.str m.toString),
    ("declarations", toJson written),
    ("syntax", toJson parsers.size),
    ("truncated", toJson truncatedCount),
    ("errors", toJson errored),
    ("left_out", Json.mkObj [
      ("internal", toJson internal),
      ("auxiliary", toJson aux),
      ("sorry", toJson sorryCount)])])]).compress

def usage : String := "usage: qed-index OUT MODULE..."

end QedIndex

open QedIndex in
unsafe def main (args : List String) : IO UInt32 := do
  match args with
  | out :: mods@(_ :: _) =>
    initSearchPath (← findSysroot)
    enableInitializersExecution
    let mods := mods.toArray.map String.toName
    let env ← importModules (mods.map fun m => { module := m }) {} (leakEnv := true)
      (loadExts := true)
    let h ← IO.FS.Handle.mk out .write
    h.putStrLn <| (Json.mkObj [("meta", Json.mkObj [
      ("format", Json.str formatName),
      ("lean", Json.mkObj [("version", Json.str Lean.versionString),
        ("githash", Json.str Lean.githash)]),
      ("modules", toJson (mods.map (·.toString)))])]).compress
    for m in mods do
      indexModule h env m
    h.flush
    return 0
  | _ => do
    IO.eprintln usage
    return 2
