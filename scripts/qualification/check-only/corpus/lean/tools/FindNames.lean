/-
Finds library constants the corpus needs, in the toolchain and library the corpus is made with:

  lean --run FindNames.lean private MODULE  a private constant of MODULE's closure whose display
                                            name no constant has, as `<name>\t<display name>`
  lean --run FindNames.lean sorry MODULE    a theorem of MODULE itself, without universe
                                            parameters, whose proof uses `sorryAx`

Each prints the first match in the order of the names' strings, so that the corpus is the same
every time it is made from the same images.
-/
import Lean

open Lean

def firstBy (xs : Array Name) : Option Name :=
  (xs.qsort (fun a b => a.toString < b.toString))[0]?

def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  match args with
  | ["private", m] =>
    let env ← importModules #[{ module := m.toName }] {}
    let mut found : Array Name := #[]
    for (n, _) in env.constants.map₁.toList do
      if isPrivateName n then
        if let some u := privateToUserName? n then
          if !env.contains u && !u.isInternal && u.components.length ≥ 2 then
            found := found.push n
    match firstBy found with
    | some n =>
      IO.println s!"{n}\t{(privateToUserName? n).getD n}"
      return 0
    | none => return 1
  | "sorry" :: parts@(_ :: _) =>
    let m := parts.foldl Name.str Name.anonymous
    let env ← importModules #[{ module := m }] {}
    let some idx := env.getModuleIdx? m | return 1
    let mut found : Array Name := #[]
    for (n, ci) in env.constants.map₁.toList do
      if env.getModuleIdxFor? n == some idx && !n.isInternal then
        if let .thmInfo v := ci then
          if v.levelParams.isEmpty && v.value.getUsedConstants.contains ``sorryAx then
            found := found.push n
    match firstBy found with
    | some n =>
      IO.println s!"{n}"
      return 0
    | none => return 1
  | _ =>
    IO.eprintln "usage: FindNames.lean private|sorry MODULE"
    return 2
