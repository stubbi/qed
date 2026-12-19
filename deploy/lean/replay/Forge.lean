import Lean.Environment

open Lean

/-!
Rewrites a compiled module the way a build that runs hostile code could, for same-verdicts.sh.

    lean --run Forge.lean value <in.olean> <out.olean> <module> <constant> <replacement>
    lean --run Forge.lean import <in.olean> <out.olean> <module> <imported module>

`value` makes the value of the definition or theorem `constant` the constant `replacement`. The
kernel never checked it: the module's name list and constant list still agree, as
`qed-modcheck` requires. `import` adds an import to the module's header.
-/

def main (args : List String) : IO UInt32 := do
  let (op, src, dst, mod, rest) ← match args with
    | op :: src :: dst :: mod :: rest => pure (op, src, dst, mod.toName, rest)
    | _ => throw <| IO.userError "usage: Forge.lean value|import <in> <out> <module> ..."
  let (data, _) ← readModuleData src
  let data ← match op, rest with
    | "value", [c, v] =>
      let c := c.toName
      unless data.constNames.contains c do
        throw <| IO.userError s!"{mod} has no constant {c}"
      pure { data with constants := data.constants.map fun
        | .thmInfo t => if t.name == c then .thmInfo { t with value := mkConst v.toName } else .thmInfo t
        | .defnInfo d => if d.name == c then .defnInfo { d with value := mkConst v.toName } else .defnInfo d
        | ci => ci }
    | "import", [i] => pure { data with imports := data.imports.push { module := i.toName } }
    | _, _ => throw <| IO.userError s!"unknown forgery {op} {rest}"
  saveModuleDataParts mod #[(dst, data)]
  return 0
