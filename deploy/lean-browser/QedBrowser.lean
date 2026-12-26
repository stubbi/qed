/-
QED's entry points into Lean in the browser (docs/decisions/0060-lean-in-the-browser.md).

`build.sh` copies this file into Lean's source tree as `src/QedBrowser.lean`; the patched
lakefile builds it as the library `QedBrowser`, which `qed_browser.c` calls.

`boot` imports what a file without a header imports, once. `check` elaborates one course file
against that environment and answers in JSON: Lean's messages, the goals at a position, and
timings. It runs the commands one after another on the calling thread, as `lean` does with
`Elab.async` off, so a build without threads needs no worker to finish a check.
-/
import Lean

open Lean Elab

namespace QedBrowser

/-- What a file without a header imports (`HeaderSyntax.imports`). -/
def defaultImports : Array Import :=
  #[{ module := `Init }, { module := `Init, isMeta := true }]

/-- Import `defaultImports` from the `.olean` files on `searchPath` (`:`-separated). -/
@[export qed_browser_boot]
def boot (searchPath : String) : IO Environment := do
  searchPathRef.set (System.SearchPath.parse searchPath)
  unsafe enableInitializersExecution
  -- as `processHeaderCore` imports a file that is not a module, with `lean`'s trust level
  importModules defaultImports {} (trustLevel := 1024) (leakEnv := true) (loadExts := true)
    (level := .private)

structure Request where
  file : String
  /-- The file's module name; it decides private and auxiliary names. -/
  module : String := "Main"
  /-- Where to report the goals: line from 1, column in codepoints from 0. No line, no goals. -/
  line : Nat := 0
  column : Nat := 0
  /-- `maxHeartbeats`, in thousands as the option counts them. -/
  heartbeats : Nat := 200000
  deriving FromJson

def severity : MessageSeverity → String
  | .information => "information"
  | .warning => "warning"
  | .error => "error"

def messageJson (m : Message) : IO Json := do
  let stop := m.endPos.getD m.pos
  return Json.mkObj [
    ("severity", severity m.severity),
    ("line", m.pos.line), ("column", m.pos.column),
    ("endLine", stop.line), ("endColumn", stop.column),
    ("text", ← m.data.toString)]

/-- The goals at `pos`, as the infoview shows them. -/
def goalsAt (fileMap : FileMap) (trees : Array InfoTree) (pos : String.Pos.Raw) :
    IO (Array String) := do
  for t in trees do
    if let some r := (t.goalsAt? fileMap pos).head? then
      let ti := r.tacticInfo
      let (goals, mctx) := if r.useAfter then (ti.goalsAfter, ti.mctxAfter)
        else (ti.goalsBefore, ti.mctxBefore)
      let ctx := { r.ctxInfo with mctx }
      return ← ctx.runMetaM {} do
        goals.toArray.mapM fun g => return toString (← Meta.ppGoal g)
  return #[]

/-- Messages and info trees of every command, collected as each one is elaborated:
`elabCommandTopLevel` starts each command with empty ones. -/
partial def commands (msgs : Array Message) (trees : Array InfoTree) :
    Frontend.FrontendM (Array Message × Array InfoTree) := do
  Frontend.updateCmdPos
  let cmdState ← Frontend.getCommandState
  let scope := cmdState.scopes.head!
  let pmctx : Parser.ParserModuleContext := {
    env := cmdState.env
    options := scope.opts
    currNamespace := scope.currNamespace
    openDecls := scope.openDecls
  }
  let (cmd, ps, parsed) :=
    Parser.parseCommand (← Frontend.getInputContext) pmctx (← Frontend.getParserState) {}
  Frontend.setParserState ps
  Frontend.elabCommandAtFrontend cmd
  let st ← Frontend.getCommandState
  let mut msgs := msgs ++ parsed.toArray ++ st.messages.toArray
  -- reported later, by snapshot tasks: wait for them here so that no task outlives the check
  for t in st.snapshotTasks do
    for snap in t.get.getAll do
      msgs := msgs ++ snap.diagnostics.msgLog.toArray
  let trees := trees ++ st.infoState.trees.toArray
  if Parser.isTerminalCommand cmd then
    return (msgs, trees)
  commands msgs trees

/-- Elaborate one course file against `env` from `boot`. -/
@[export qed_browser_check]
def check (env : Environment) (request : String) : IO String := do
  let start ← IO.monoNanosNow
  let req ← match Json.parse request >>= fromJson? (α := Request) with
    | .ok r => pure r
    | .error e => throw <| IO.userError s!"bad request: {e}"
  let inputCtx := Parser.mkInputContext req.file "<course>"
  let (header, parserState, headerMsgs) ← Parser.parseHeader inputCtx
  if HeaderSyntax.isModule header || HeaderSyntax.imports header != defaultImports then
    return Json.compress <| Json.mkObj [
      ("error", "imports"),
      ("text", "Lean in this browser has only Lean's own library; QED checks this file.")]
  let opts : Options := ({} : Options)
    |>.setBool `Elab.async false
    |>.set `maxHeartbeats req.heartbeats
  let env := env.setMainModule req.module.toName
  let cmdState := Command.mkState env {} opts
  let ((msgs, trees), _) ← (commands headerMsgs.toArray #[] { inputCtx }).run
    { commandState := cmdState, parserState, cmdPos := parserState.pos }
  let elaborated ← IO.monoNanosNow
  let goals ← if req.line == 0 then pure #[] else
    goalsAt inputCtx.fileMap trees
      (inputCtx.fileMap.ofPosition { line := req.line, column := req.column })
  let done ← IO.monoNanosNow
  let ms (a b : Nat) : Float := (b - a).toFloat / 1000000
  return Json.compress <| Json.mkObj [
    ("messages", Json.arr (← msgs.mapM messageJson)),
    ("goals", toJson goals),
    ("elabMs", toJson (ms start elaborated)),
    ("goalsMs", toJson (ms elaborated done))]

end QedBrowser
