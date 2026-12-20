/-
QedDelta: the delta export, `qed-export --delta MODULE` and `qed-export --library MODULE...`
(docs/export-format.md, "The delta export").

A delta export holds one module's own declarations, as the module's compiled data holds them, and
for every constant they refer to outside the module an `extern` line: that constant's name,
universe parameters and type as this environment has them. Its first line names the module and
the module's direct imports. QED reads it as untrusted bytes: it resolves every `extern` name
against what it trusts, compares the type with its own, and checks the declarations with its own
kernels.

Expressions share a line only when they are `Expr.equal`: the same term with the same binder names
and binder kinds. lean4export shares up to `Expr.eqv`, which ignores both, so the binder data it
writes for a term can be another term's. Metadata is left out, as lean4export leaves it out by
default, and every `let` is written with `nondep` false.

`--library` imports the given modules and writes the delta export of every module of their import
closure, one after another, in the order the import read them, each module after its imports.
QED's name table builder (`qed-verify name-table`) reads that stream.

Before it writes a module, it checks that the module's data is one to one, as qed-export does for
the modules it exports: as many names as constants, the i-th constant under the i-th name, no name
twice. A module that is not makes it exit 1. QED's module check refuses such modules first; this
is a second line.

This program loads compiled modules, which are untrusted on a client. It runs no code the modules
registered: they are imported without their environment extensions, and nothing is pretty-printed.

deploy/lean/build.sh builds this file for toolchains before v4.36 only.
-/
import Lean

open Lean

namespace QedDelta

/-- The format this writes. -/
def formatName : String := "qed.delta-export/v1"

/-- An expression compared as `Expr.equal` compares it: binder names and binder kinds count. -/
structure Strict where
  e : Expr

instance : BEq Strict := ⟨fun a b => Expr.equal a.e b.e⟩
instance : Hashable Strict := ⟨fun a => a.e.hash⟩

structure Context where
  env : Environment
  /-- The module's own constants, as its compiled data holds them. -/
  own : Std.HashMap Name ConstantInfo
  /-- The module's own recursors, under each inductive type of their block. -/
  recs : Std.HashMap Name (Array Name)

structure State where
  names : Std.HashMap Name Nat := (Std.HashMap.emptyWithCapacity 4096).insert Name.anonymous 0
  levels : Std.HashMap Level Nat := (Std.HashMap.emptyWithCapacity 256).insert Level.zero 0
  exprs : Std.HashMap Strict Nat := Std.HashMap.emptyWithCapacity 16384
  nextExpr : Nat := 0
  /-- Constants already written, as own declarations or as `extern` lines. -/
  written : NameHashSet := {}

abbrev M := ReaderT Context (StateT State IO)

def emit (j : Json) : M Unit := do
  IO.println j.compress

/-- A name's parts, strings and numbers, as Lean stores them (no escaping). -/
def parts (n : Name) : Json :=
  Json.arr <| n.components.toArray.map fun c => match c with
    | .str _ s => Json.str s
    | .num _ k => toJson k
    | .anonymous => Json.null

def binderJson : BinderInfo → Json
  | .default => Json.str "default"
  | .implicit => Json.str "implicit"
  | .strictImplicit => Json.str "strictImplicit"
  | .instImplicit => Json.str "instImplicit"

def hintsJson : ReducibilityHints → Json
  | .opaque => Json.str "opaque"
  | .abbrev => Json.str "abbrev"
  | .regular h => Json.mkObj [("regular", toJson h.toNat)]

def safetyJson : DefinitionSafety → Json
  | .«unsafe» => Json.str "unsafe"
  | .safe => Json.str "safe"
  | .«partial» => Json.str "partial"

def quotJson : QuotKind → Json
  | .type => Json.str "type"
  | .ctor => Json.str "ctor"
  | .lift => Json.str "lift"
  | .ind => Json.str "ind"

partial def dumpName (n : Name) : M Nat := do
  if let some i := (← get).names[n]? then
    return i
  let j ← match n with
    | .anonymous => pure Json.null
    | .str p s => do
      let pi ← dumpName p
      pure <| Json.mkObj [("str", Json.mkObj [("pre", toJson pi), ("str", Json.str s)])]
    | .num p k => do
      let pi ← dumpName p
      pure <| Json.mkObj [("num", Json.mkObj [("pre", toJson pi), ("i", toJson k)])]
  let i := (← get).names.size
  emit (j.setObjVal! "in" (toJson i))
  modify fun s => { s with names := s.names.insert n i }
  return i

partial def dumpLevel (l : Level) : M Nat := do
  if let some i := (← get).levels[l]? then
    return i
  let j ← match l with
    | .succ a => do
      let ai ← dumpLevel a
      pure <| Json.mkObj [("succ", toJson ai)]
    | .max a b => do
      let ai ← dumpLevel a
      let bi ← dumpLevel b
      pure <| Json.mkObj [("max", toJson #[ai, bi])]
    | .imax a b => do
      let ai ← dumpLevel a
      let bi ← dumpLevel b
      pure <| Json.mkObj [("imax", toJson #[ai, bi])]
    | .param n => do
      let ni ← dumpName n
      pure <| Json.mkObj [("param", toJson ni)]
    | .zero => pure Json.null
    | .mvar _ => throw <| IO.userError "cannot export a universe level metavariable"
  let i := (← get).levels.size
  emit (j.setObjVal! "il" (toJson i))
  modify fun s => { s with levels := s.levels.insert l i }
  return i

def dumpLevelParams (ls : List Name) : M Json := do
  let is ← ls.mapM dumpName
  return toJson is

partial def dumpExpr (e : Expr) : M Nat := do
  if let .mdata _ b := e then
    return ← dumpExpr b
  if let some i := (← get).exprs[(⟨e⟩ : Strict)]? then
    return i
  let j ← match e with
    | .bvar k => pure <| Json.mkObj [("bvar", toJson k)]
    | .sort l => do
      let li ← dumpLevel l
      pure <| Json.mkObj [("sort", toJson li)]
    | .const n us => do
      let ni ← dumpName n
      let ls ← us.mapM dumpLevel
      pure <| Json.mkObj [("const", Json.mkObj [("name", toJson ni), ("us", toJson ls)])]
    | .app f a => do
      let fi ← dumpExpr f
      let ai ← dumpExpr a
      pure <| Json.mkObj [("app", Json.mkObj [("fn", toJson fi), ("arg", toJson ai)])]
    | .lam n t b bi => do
      let ni ← dumpName n
      let ti ← dumpExpr t
      let bj ← dumpExpr b
      pure <| Json.mkObj [("lam", Json.mkObj [("name", toJson ni), ("type", toJson ti),
        ("body", toJson bj), ("binderInfo", binderJson bi)])]
    | .forallE n t b bi => do
      let ni ← dumpName n
      let ti ← dumpExpr t
      let bj ← dumpExpr b
      pure <| Json.mkObj [("forallE", Json.mkObj [("name", toJson ni), ("type", toJson ti),
        ("body", toJson bj), ("binderInfo", binderJson bi)])]
    | .letE n t v b _ => do
      let ni ← dumpName n
      let ti ← dumpExpr t
      let vi ← dumpExpr v
      let bj ← dumpExpr b
      pure <| Json.mkObj [("letE", Json.mkObj [("name", toJson ni), ("type", toJson ti),
        ("value", toJson vi), ("body", toJson bj), ("nondep", toJson false)])]
    | .proj s k b => do
      let si ← dumpName s
      let bj ← dumpExpr b
      pure <| Json.mkObj [("proj", Json.mkObj [("typeName", toJson si), ("idx", toJson k),
        ("struct", toJson bj)])]
    | .lit (.natVal k) => pure <| Json.mkObj [("natVal", Json.str (toString k))]
    | .lit (.strVal s) => pure <| Json.mkObj [("strVal", Json.str s)]
    | .mdata _ _ => throw <| IO.userError "metadata is left out before this point"
    | .fvar _ => throw <| IO.userError "cannot export a free variable"
    | .mvar _ => throw <| IO.userError "cannot export a metavariable"
  let i := (← get).nextExpr
  emit (j.setObjVal! "ie" (toJson i))
  modify fun s => { s with exprs := s.exprs.insert ⟨e⟩ i, nextExpr := i + 1 }
  return i

/-- The constants `e` names: in `const` nodes, and as the structure of a projection. `acc` holds
the subterms seen, so that a shared subterm is visited once. -/
partial def collect (e : Expr) (acc : Std.HashSet Expr × NameHashSet) :
    Std.HashSet Expr × NameHashSet :=
  let (seen, ns) := acc
  if seen.contains e then acc
  else
    let seen := seen.insert e
    match e with
    | .const n _ => (seen, ns.insert n)
    | .proj s _ b => collect b (seen, ns.insert s)
    | .app f a => collect a (collect f (seen, ns))
    | .lam _ t b _ => collect b (collect t (seen, ns))
    | .forallE _ t b _ => collect b (collect t (seen, ns))
    | .letE _ t v b _ => collect b (collect v (collect t (seen, ns)))
    | .mdata _ b => collect b (seen, ns)
    | _ => (seen, ns)

/-- The expressions of a constant: its type, and its value or its recursor rules. -/
def exprsOf : ConstantInfo → List Expr
  | .defnInfo v => [v.type, v.value]
  | .thmInfo v => [v.type, v.value]
  | .opaqueInfo v => [v.type, v.value]
  | .recInfo v => v.type :: v.rules.map (·.rhs)
  | ci => [ci.type]

/-- The constants some constants refer to, in the order of their names. -/
def refsOf (cis : List ConstantInfo) : Array Name :=
  let start : Std.HashSet Expr × NameHashSet := ({}, {})
  let (_, ns) := cis.foldl (fun acc ci => (exprsOf ci).foldl (fun acc e => collect e acc) acc) start
  ns.toArray.qsort (fun a b => a.toString < b.toString)

def dumpLine (ci : ConstantInfo) : M Unit := do
  match ci with
  | .axiomInfo v => do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    emit <| Json.mkObj [("axiom", Json.mkObj [("name", toJson n), ("levelParams", lp),
      ("type", toJson t), ("isUnsafe", toJson v.isUnsafe)])]
  | .defnInfo v => do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    let x ← dumpExpr v.value
    let all ← v.all.mapM dumpName
    emit <| Json.mkObj [("def", Json.mkObj [("name", toJson n), ("levelParams", lp),
      ("type", toJson t), ("value", toJson x), ("hints", hintsJson v.hints),
      ("safety", safetyJson v.safety), ("all", toJson all)])]
  | .thmInfo v => do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    let x ← dumpExpr v.value
    let all ← v.all.mapM dumpName
    emit <| Json.mkObj [("thm", Json.mkObj [("name", toJson n), ("levelParams", lp),
      ("type", toJson t), ("value", toJson x), ("all", toJson all)])]
  | .opaqueInfo v => do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    let x ← dumpExpr v.value
    let all ← v.all.mapM dumpName
    emit <| Json.mkObj [("opaque", Json.mkObj [("name", toJson n), ("levelParams", lp),
      ("type", toJson t), ("value", toJson x), ("all", toJson all),
      ("isUnsafe", toJson v.isUnsafe)])]
  | .quotInfo v => do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    emit <| Json.mkObj [("quot", Json.mkObj [("name", toJson n), ("levelParams", lp),
      ("type", toJson t), ("kind", quotJson v.kind)])]
  | _ => throw <| IO.userError s!"{ci.name} belongs to an inductive block"

/-- An `extern` line: a constant outside the module, by name, with its universe parameters and
its type as this environment has it. -/
def dumpExtern (n : Name) : M Unit := do
  modify fun s => { s with written := s.written.insert n }
  let some ci := (← read).env.find? n
    | throw <| IO.userError s!"the module refers to {n}, which its environment does not have"
  let ni ← dumpName n
  let lp ← dumpLevelParams ci.levelParams
  let t ← dumpExpr ci.type
  emit <| Json.mkObj [("extern", Json.mkObj [("name", toJson ni), ("levelParams", lp),
    ("type", toJson t)])]

def ownInduct (n : Name) : M InductiveVal := do
  match (← read).own[n]? with
  | some (.inductInfo v) => return v
  | _ => throw <| IO.userError s!"the inductive type {n} is not the module's own"

mutual

/-- Write constant `n` unless it is written: an own constant after everything it refers to, any
other as an `extern` line. -/
partial def need (n : Name) : M Unit := do
  if (← get).written.contains n then
    return
  match (← read).own[n]? with
  | some ci => ownConst ci
  | none => dumpExtern n

/-- An own constant; an inductive type, a constructor or a recursor with its whole block. -/
partial def ownConst (ci : ConstantInfo) : M Unit := do
  match ci with
  | .inductInfo v => dumpBlock v.all
  | .ctorInfo v => do
    let t ← ownInduct v.induct
    dumpBlock t.all
  | .recInfo v => dumpBlock v.all
  | _ => do
    modify fun s => { s with written := s.written.insert ci.name }
    for r in refsOf [ci] do
      need r
    dumpLine ci

/-- An inductive block: its types, their constructors and the module's recursors for them, in one
line, after everything they refer to outside the block. The recursors come in `Name.quickCmp`
order, hash first, as lean4export writes them (it keeps them in a `NameSet`): a block's closure
hash depends on the order of its members. -/
partial def dumpBlock (types : List Name) : M Unit := do
  let ctx ← read
  let mut inds : Array InductiveVal := #[]
  for t in types do
    inds := inds.push (← ownInduct t)
  let mut ctors : Array ConstructorVal := #[]
  for v in inds do
    for c in v.ctors do
      match ctx.own[c]? with
      | some (.ctorInfo cv) => ctors := ctors.push cv
      | _ => throw <| IO.userError s!"the constructor {c} is not the module's own"
  let mut recNames : Array Name := #[]
  for t in types do
    for r in ctx.recs.getD t #[] do
      unless recNames.contains r do
        recNames := recNames.push r
  recNames := recNames.qsort (fun a b => Name.quickCmp a b == .lt)
  let mut recs : Array RecursorVal := #[]
  for r in recNames do
    match ctx.own[r]? with
    | some (.recInfo rv) => recs := recs.push rv
    | _ => throw <| IO.userError s!"the recursor {r} is not the module's own"
  let members : List ConstantInfo :=
    inds.toList.map ConstantInfo.inductInfo ++ ctors.toList.map ConstantInfo.ctorInfo ++
      recs.toList.map ConstantInfo.recInfo
  for m in members do
    modify fun s => { s with written := s.written.insert m.name }
  for r in refsOf members do
    need r
  let mut tj : Array Json := #[]
  for v in inds do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    let all ← v.all.mapM dumpName
    let cs ← v.ctors.mapM dumpName
    tj := tj.push <| Json.mkObj [("name", toJson n), ("levelParams", lp), ("type", toJson t),
      ("numParams", toJson v.numParams), ("numIndices", toJson v.numIndices),
      ("all", toJson all), ("ctors", toJson cs), ("numNested", toJson v.numNested),
      ("isRec", toJson v.isRec), ("isReflexive", toJson v.isReflexive),
      ("isUnsafe", toJson v.isUnsafe)]
  let mut cj : Array Json := #[]
  for v in ctors do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    let i ← dumpName v.induct
    cj := cj.push <| Json.mkObj [("name", toJson n), ("levelParams", lp), ("type", toJson t),
      ("induct", toJson i), ("cidx", toJson v.cidx), ("numParams", toJson v.numParams),
      ("numFields", toJson v.numFields), ("isUnsafe", toJson v.isUnsafe)]
  let mut rj : Array Json := #[]
  for v in recs do
    let n ← dumpName v.name
    let lp ← dumpLevelParams v.levelParams
    let t ← dumpExpr v.type
    let all ← v.all.mapM dumpName
    let mut rules : Array Json := #[]
    for rule in v.rules do
      let c ← dumpName rule.ctor
      let rhs ← dumpExpr rule.rhs
      rules := rules.push <| Json.mkObj [("ctor", toJson c), ("nfields", toJson rule.nfields),
        ("rhs", toJson rhs)]
    rj := rj.push <| Json.mkObj [("name", toJson n), ("levelParams", lp), ("type", toJson t),
      ("all", toJson all), ("numParams", toJson v.numParams),
      ("numIndices", toJson v.numIndices), ("numMotives", toJson v.numMotives),
      ("numMinors", toJson v.numMinors), ("rules", Json.arr rules), ("k", toJson v.k),
      ("isUnsafe", toJson v.isUnsafe)]
  emit <| Json.mkObj [("inductive", Json.mkObj [("types", Json.arr tj), ("ctors", Json.arr cj),
    ("recs", Json.arr rj)])]

end

/-- The module's data is one to one: as many names as constants, the i-th constant under the i-th
name, no name twice. -/
def checkModule (m : Name) (d : ModuleData) : IO Unit := do
  if d.constNames.size != d.constants.size then
    throw <| IO.userError s!"{m}: {d.constNames.size} names but {d.constants.size} constants"
  let mut seen : NameHashSet := {}
  for j in [:d.constNames.size] do
    let n := d.constNames[j]!
    if d.constants[j]!.name != n || seen.contains n then
      throw <| IO.userError s!"{m}: the names and constants of the module disagree at {n}"
    seen := seen.insert n

/-- The delta export of module `m`, whose data is `d`, in the environment `env`. -/
def writeModule (env : Environment) (m : Name) (d : ModuleData) : IO Unit := do
  checkModule m d
  let mut own : Std.HashMap Name ConstantInfo := {}
  let mut recs : Std.HashMap Name (Array Name) := {}
  for ci in d.constants do
    own := own.insert ci.name ci
    if let .recInfo v := ci then
      for t in v.all do
        recs := recs.insert t ((recs.getD t #[]).push v.name)
  let header := Json.mkObj [("meta", Json.mkObj [
    ("exporter", Json.mkObj [("name", Json.str "qed-export"), ("version", Json.str formatName)]),
    ("format", Json.mkObj [("version", Json.str "3.1.0")]),
    ("lean", Json.mkObj [("version", Json.str Lean.versionString),
      ("githash", Json.str Lean.githash)]),
    ("qed", Json.mkObj [("delta", Json.str formatName), ("module", parts m),
      ("imports", Json.arr (d.imports.map fun i => parts i.module))])])]
  IO.println header.compress
  let names := d.constNames.qsort (fun a b => a.toString < b.toString)
  let act : M Unit := do
    for n in names do
      need n
  let ctx : Context := { env := env, own := own, recs := recs }
  let _ ← (act.run ctx).run {}

def usage : String :=
  "usage: qed-export --delta MODULE | qed-export --library MODULE..."

/-- `qed-export --delta MODULE`: the delta export of one module, in the environment of its own
imports. `qed-export --library MODULE...`: the delta export of every module of the import closure
of the given modules, one after another. -/
def main (args : List String) : IO UInt32 := do
  match args with
  | ["--delta", m] => do
    let m := m.toName
    let env ← importModules #[{ module := m }] {}
    let some i := env.header.moduleNames.toList.idxOf? m | do
      IO.eprintln s!"{m} is not a module of the environment it was imported into"
      return 1
    let some d := env.header.moduleData[i]? | do
      IO.eprintln s!"{m} has no module data"
      return 1
    writeModule env m d
    return 0
  | "--library" :: mods@(_ :: _) => do
    let env ← importModules (mods.toArray.map fun m => { module := m.toName }) {}
    for i in [:env.header.moduleNames.size] do
      let some d := env.header.moduleData[i]? | continue
      writeModule env env.header.moduleNames[i]! d
    return 0
  | _ => do
    IO.eprintln usage
    return 2

end QedDelta
