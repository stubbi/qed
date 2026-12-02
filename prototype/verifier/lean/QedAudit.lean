/-
QED audit program. Standalone: `lean --run QedAudit.lean NONCE MODE SUBMISSION TARGET_MODULE TARGET CANDIDATE...`
MODE is `audit` or `audit+kernel`.

It loads the compiled submission as data (`importModules`). No code of the submission runs here: no
initializer, no elaborator, no attribute handler. It prints exactly one line on standard output,

    QED_AUDIT <NONCE> {json}

and the verifier believes nothing else. The report says
  * which candidate theorem the submission module itself declares,
  * whether its statement is, as an elaborated term, the registered statement or its negation,
    where the registered statement must be declared by the registered module and by no other,
  * that the registered statement is a proposition,
  * which axioms the theorem depends on (transitively), and which of them the submission declared itself,
  * with MODE `audit+kernel`: that every declaration of the submission module passes the kernel again, starting
    from the environment of its imports (the check `leanchecker` makes; the verifier asks for it here when it
    does not run `leanchecker`, so that no pass is ever issued without a kernel re-check outside the process
    that elaborated the submission).

A problem with the submission is reported as {"ok": false, "reason": ...}. A problem with the registered
statement itself is reported with "fault": true.
-/
import Lean
import Lean.Replay
open Lean

namespace QedAudit

def moduleIdx? (env : Environment) (m : Name) : Option Nat := Id.run do
  let names := env.header.moduleNames
  for i in [0:names.size] do
    if names[i]! == m then return some i
  return none

def declModule? (env : Environment) (n : Name) : Option Nat :=
  (env.getModuleIdxFor? n).map (·.toNat)

def kindOf : ConstantInfo → String
  | .thmInfo _ => "theorem" | .defnInfo _ => "def" | .axiomInfo _ => "axiom" | .opaqueInfo _ => "opaque"
  | .inductInfo _ => "inductive" | .ctorInfo _ => "constructor" | .recInfo _ => "recursor" | .quotInfo _ => "quot"

def run (args : List String) : IO UInt32 := do
  let nonce :: mode :: subName :: tmodName :: targetName :: candNames := args
    | do IO.eprintln "usage: QedAudit NONCE MODE SUBMISSION TARGET_MODULE TARGET CANDIDATE..."; return 2
  if mode != "audit" && mode != "audit+kernel" then
    IO.eprintln "MODE must be audit or audit+kernel"; return 2
  let sub := subName.toName
  let tmod := tmodName.toName
  let target := targetName.toName
  let cands := candNames.map String.toName
  initSearchPath (← findSysroot)
  let env ← importModules #[{ module := sub }] {} (trustLevel := 0)
  let report (fields : List (String × Json)) : IO UInt32 := do
    IO.println s!"QED_AUDIT {nonce} {(Json.mkObj fields).compress}"
    return 0
  let fail (reason : String) : IO UInt32 := report [("ok", Json.bool false), ("reason", Json.str reason)]
  let fault (reason : String) : IO UInt32 :=
    report [("ok", Json.bool false), ("fault", Json.bool true), ("reason", Json.str reason)]
  let some subIdx := moduleIdx? env sub | fault s!"module {sub} is not in its own environment"
  -- the registered statement: declared by the registered module, and by that module only
  let some tinfo := env.find? target
    | fail s!"the submission does not import the registered statement: {target} is not in its environment"
  let some tmodIdx := moduleIdx? env tmod
    | fail s!"the submission does not import the registered statement module {tmod}"
  if tmodIdx == subIdx then return ← fault s!"the statement module and the submission have the same name"
  if declModule? env target != some tmodIdx then
    return ← fail s!"{target} is declared by another module than the registered {tmod}: the statement was shadowed"
  -- the proposition a proof is expected of, written with the statement's own universe names
  let tlevels := tinfo.levelParams.map mkLevelParam
  let mut expected : Array Expr := #[]
  if tinfo.type.isProp then
    -- the target is itself a proposition (`def H : Prop := …`): prove the constant, or its definition
    expected := expected.push (mkConst target tlevels)
    if let .defnInfo d := tinfo then expected := expected.push d.value
  else
    let ctx : Core.Context := { fileName := "<audit>", fileMap := default }
    let isProp ← try
        let (b, _) ← ((Meta.isProp tinfo.type).run' : CoreM Bool).toIO ctx { env := env }
        pure b
      catch _ => pure false
    if !isProp then
      return ← fault s!"the registered statement {target} is not a proposition, so nothing can prove it"
    expected := expected.push tinfo.type
  -- candidates the submission module declares itself, in the order given
  let declared := cands.filter fun c => env.contains c
  let own := declared.filter fun c => declModule? env c == some subIdx
  if own.isEmpty then
    if declared.isEmpty then return ← fail "none of the expected theorem names is declared"
    return ← fail s!"{declared.head!} is not declared by the submission itself"
  let judge (c : Name) : Option (ConstantInfo × Bool × Bool) := do
    let info ← env.find? c
    let lvls := info.levelParams.map mkLevelParam
    if tinfo.levelParams.length != lvls.length then return (info, false, false)
    let exp := expected.map (·.instantiateLevelParams tinfo.levelParams lvls)
    let isProof := exp.any (· == info.type)
    let isDisproof := exp.any (fun e => mkApp (mkConst ``Not) e == info.type)
    return (info, isProof, isDisproof)
  -- take the first candidate that states the registered statement; otherwise report on the first one
  let mut pick : Option (Name × ConstantInfo × Bool × Bool) := none
  for c in own do
    if let some (info, p, d) := judge c then
      if p || d then
        pick := some (c, info, p, d)
        break
      if pick.isNone then pick := some (c, info, p, d)
  let some (sol, sinfo, isProof, isDisproof) := pick | fail "submitted theorem not found"
  let (axs0, _) ← (collectAxioms sol : CoreM (Array Name)).toIO
    { fileName := "<audit>", fileMap := default } { env := env }
  let axs := axs0.qsort Name.lt
  let ownAxs := axs.filter fun a => declModule? env a == some subIdx
  -- optional kernel re-check of the whole submission module, on top of the environment of its imports
  let mut kernel := "not run"
  if mode == "audit+kernel" then
    let some md := env.header.moduleData[subIdx]? | return ← fault "no module data for the submission"
    let base ← importModules md.imports {} (trustLevel := 0)
    let mut consts : Std.HashMap Name ConstantInfo := {}
    for n in md.constNames, ci in md.constants do
      consts := consts.insert n ci
    try
      discard <| base.replay consts
      kernel := "pass"
    catch e =>
      return ← fail s!"kernel replay rejected the compiled proof: {e}"
  report [("ok", Json.bool true), ("kernel", Json.str kernel),
    ("own_axioms", Json.arr (ownAxs.map (fun a => Json.str a.toString))), ("theorem", Json.str sol.toString), ("kind", Json.str (kindOf sinfo)),
    ("target", Json.str target.toString), ("target_module", Json.str tmod.toString),
    ("statement_match", Json.bool (isProof || isDisproof)),
    ("polarity", Json.str (if isProof then "proof" else if isDisproof then "disproof" else "none")),
    ("axioms", Json.arr (axs.map (fun a => Json.str a.toString)))]

end QedAudit

def main (args : List String) : IO UInt32 := QedAudit.run args
