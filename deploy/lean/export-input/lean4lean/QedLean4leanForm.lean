import Lean.Declaration
import Std.Data.HashMap

open Lean

/-!
# The canonical form, as `qed-lean4lean-export` reads and writes it

`qed.canonical-export/v1` is specified in docs/export-format.md, "The canonical form", and
`qed.kernel-input/v1` in deploy/lean/export-input/README.md. This file is the reading and the
writing of `qed-lean4lean-export`, the export input of the counted kernel `lean4lean-4.33.1`
(ADR 0056, decision 5). It shares no code with the export input of `lean-4.33.1`
(`deploy/lean/export-input/leanchecker/`), and it does not use `Lean.Json`: it reads bytes with
a parser of its own, which takes only the canonical spelling (rule 2). No space, keys in byte
order and each once, the escapes `\"`, `\\`, `\n`, `\r` and `\u00xx` (lower case, below U+0020)
and no other, natural numbers in decimal with no leading zero. Every object must have exactly the
keys its line kind has.
-/

namespace QedLean4leanForm

/-! ## JSON, as the canonical form spells it -/

/-- A JSON value of the canonical form: no null, no negative or fractional number. -/
inductive J where
  | obj (fields : Array (String × J))
  | arr (items : Array J)
  | str (s : String)
  | num (n : Nat)
  | bool (b : Bool)
  deriving Inhabited

/-- The byte at `i`, as a number. -/
private def byteAt (b : ByteArray) (i : Nat) : Option Nat :=
  if i < b.size then some (b.get! i).toNat else none

private def lowerHex : Option Nat → Option Nat
  | some c =>
    if 0x30 ≤ c && c ≤ 0x39 then some (c - 0x30)
    else if 0x61 ≤ c && c ≤ 0x66 then some (c - 0x61 + 10)
    else none
  | none => none

/-- The string that starts at `i`, just after its opening quote. -/
partial def parseStr (b : ByteArray) (i : Nat) (acc : ByteArray) : Except String (String × Nat) :=
  match byteAt b i with
  | none => .error "a string with no closing quote"
  | some 0x22 =>
    match String.fromUTF8? acc with
    | some s => .ok (s, i + 1)
    | none => .error "a string that is not UTF-8"
  | some 0x5c =>
    match byteAt b (i + 1) with
    | some 0x22 => parseStr b (i + 2) (acc.push 0x22)
    | some 0x5c => parseStr b (i + 2) (acc.push 0x5c)
    | some 0x6e => parseStr b (i + 2) (acc.push 0x0a)
    | some 0x72 => parseStr b (i + 2) (acc.push 0x0d)
    | some 0x75 =>
      if byteAt b (i + 2) == some 0x30 && byteAt b (i + 3) == some 0x30 then
        match lowerHex (byteAt b (i + 4)), lowerHex (byteAt b (i + 5)) with
        | some h, some l =>
          let c := h * 16 + l
          if c < 0x20 && c != 0x0a && c != 0x0d then parseStr b (i + 6) (acc.push c.toUInt8)
          else .error s!"the escape of character {c}, which the canonical form writes as itself or as \\n or \\r"
        | _, _ => .error "a \\u escape that is not four lower-case hex digits"
      else .error "a \\u escape of a character the canonical form writes as itself"
    | _ => .error "an escape the canonical form does not have"
  | some c =>
    if c < 0x20 then .error "a control character written as itself in a string"
    else parseStr b (i + 1) (acc.push c.toUInt8)

private def digitAt (b : ByteArray) (j : Nat) : Option Nat :=
  match byteAt b j with
  | some c => if 0x30 ≤ c && c ≤ 0x39 then some (c - 0x30) else none
  | none => none

private partial def digitsFrom (b : ByteArray) (j acc : Nat) : Nat × Nat :=
  match digitAt b j with
  | some d => digitsFrom b (j + 1) (acc * 10 + d)
  | none => (acc, j)

/-- The digits that start at `i`: one or more, and no leading zero. -/
def parseNum (b : ByteArray) (i : Nat) : Except String (Nat × Nat) :=
  match digitAt b i with
  | none => .error s!"no value at byte {i}"
  | some 0 => if (digitAt b (i + 1)).isSome then .error "a number with a leading zero" else .ok (0, i + 1)
  | some _ => .ok (digitsFrom b i 0)

private def literal (b : ByteArray) (i : Nat) (word : String) : Bool :=
  let w := word.toUTF8
  i + w.size ≤ b.size && (List.range w.size).all fun k => b.get! (i + k) == w.get! k

mutual
/-- The value that starts at `i`. -/
partial def parseValue (b : ByteArray) (i : Nat) : Except String (J × Nat) :=
  match byteAt b i with
  | some 0x7b => parseObj b (i + 1) #[]
  | some 0x5b =>
    if byteAt b (i + 1) == some 0x5d then .ok (.arr #[], i + 2) else parseArr b (i + 1) #[]
  | some 0x22 => do let (s, j) ← parseStr b (i + 1) .empty; pure (.str s, j)
  | some 0x74 => if literal b i "true" then .ok (.bool true, i + 4) else .error "not a value"
  | some 0x66 => if literal b i "false" then .ok (.bool false, i + 5) else .error "not a value"
  | _ => do let (n, j) ← parseNum b i; pure (.num n, j)

/-- The fields of an object, from just after `{` or a `,`. -/
partial def parseObj (b : ByteArray) (i : Nat) (fs : Array (String × J)) : Except String (J × Nat) := do
  if fs.isEmpty && byteAt b i == some 0x7d then return (.obj fs, i + 1)
  unless byteAt b i == some 0x22 do throw s!"no key at byte {i}"
  let (k, j) ← parseStr b (i + 1) .empty
  if let some (prev, _) := fs.back? then
    unless prev < k do throw s!"key {k} after key {prev}: the keys are not in byte order, each once"
  unless byteAt b j == some 0x3a do throw s!"no colon after key {k}"
  let (v, j) ← parseValue b (j + 1)
  let fs := fs.push (k, v)
  match byteAt b j with
  | some 0x2c => parseObj b (j + 1) fs
  | some 0x7d => return (.obj fs, j + 1)
  | _ => throw s!"neither a comma nor a closing brace after key {k}"

/-- The items of a non-empty array, from just after `[` or a `,`. -/
partial def parseArr (b : ByteArray) (i : Nat) (xs : Array J) : Except String (J × Nat) := do
  let (v, j) ← parseValue b i
  let xs := xs.push v
  match byteAt b j with
  | some 0x2c => parseArr b (j + 1) xs
  | some 0x5d => return (.arr xs, j + 1)
  | _ => throw "neither a comma nor a closing bracket in an array"
end

/-- A whole line: one object and nothing after it. -/
def parseLine (line : String) : Except String J := do
  let b := line.toUTF8
  unless byteAt b 0 == some 0x7b do throw "the line is not an object"
  let (v, j) ← parseValue b 0
  unless j == b.size do throw s!"bytes after the object, from byte {j}"
  return v

def J.keys : J → Array String
  | .obj fs => fs.map (·.1)
  | _ => #[]

/-- The values of an object with exactly `keys`, in that order. -/
def J.exactly (j : J) (keys : List String) (what : String) : Except String (Array J) :=
  match j with
  | .obj fs =>
    if (fs.map (·.1)).toList == keys then .ok (fs.map (·.2))
    else .error s!"{what} has the keys {fs.map (·.1)}, where the canonical form has {keys}"
  | _ => .error s!"{what} is not an object"

def J.nat : J → Except String Nat
  | .num n => .ok n
  | _ => .error "not a natural number"

def J.text : J → Except String String
  | .str s => .ok s
  | _ => .error "not a string"

def J.flag : J → Except String Bool
  | .bool v => .ok v
  | _ => .error "not true or false"

def J.items : J → Except String (Array J)
  | .arr xs => .ok xs
  | _ => .error "not an array"

/-! ## Spelling -/

/-- A string as the canonical form spells it. -/
def quote (s : String) : String := Id.run do
  let digits := "0123456789abcdef".toList.toArray
  let mut out := "\""
  for c in s.toList do
    let n := c.toNat
    if c == '"' then out := out ++ "\\\""
    else if c == '\\' then out := out ++ "\\\\"
    else if n == 10 then out := out ++ "\\n"
    else if n == 13 then out := out ++ "\\r"
    else if n < 32 then out := ((out ++ "\\u00").push digits[n / 16]!).push digits[n % 16]!
    else out := out.push c
  return out.push '"'

/-- Line 1 of every unit: the canonical form's meta line for the Lean this kernel was built with. -/
def metaLine : String :=
  "{\"meta\":{\"exporter\":{\"name\":\"qed\",\"version\":\"qed.canonical-export/v1\"}," ++
    "\"format\":{\"version\":\"3.1.0\"},\"lean\":{\"githash\":" ++ quote Lean.githash ++
    ",\"version\":" ++ quote Lean.versionString ++ "}}}"

/-! ## Reading -/

/-- One declaration line. -/
inductive Item where
  | defn (v : DefinitionVal)
  | thm (v : TheoremVal)
  | opaq (v : OpaqueVal)
  | block (types : Array InductiveVal) (ctors : Array ConstructorVal) (recs : Array RecursorVal)
  deriving Inhabited

def Item.constants : Item → Array ConstantInfo
  | .defn v => #[.defnInfo v]
  | .thm v => #[.thmInfo v]
  | .opaq v => #[.opaqueInfo v]
  | .block ts cs rs => ts.map .inductInfo ++ cs.map .ctorInfo ++ rs.map .recInfo

def Item.name : Item → Name
  | .defn v => v.name
  | .thm v => v.name
  | .opaq v => v.name
  | .block ts _ _ => if h : 0 < ts.size then ts[0].name else .anonymous

/-- The recursors of a block, as the canonical form orders them: each type's `rec`, then the
nested occurrences' `rec_1` to `rec_<numNested>` under the first type. -/
def blockRecursors (ts : Array InductiveVal) : Array Name := Id.run do
  let mut out : Array Name := #[]
  for t in ts do out := out.push (.str t.name "rec")
  if h : 0 < ts.size then
    let t := ts[0]
    for k in List.range t.numNested do out := out.push (.str t.name ("rec_" ++ toString (k + 1)))
  return out

structure Tables where
  names : Array Name := #[Name.anonymous]
  levels : Array Level := #[Level.zero]
  exprs : Array Expr := #[]
  items : Array Item := #[]

abbrev R := StateT Tables (Except String)

private def lift (what : String) (x : Except String α) : R α :=
  match x with
  | .ok a => pure a
  | .error e => throw (what ++ ": " ++ e)

private def nameAt (j : J) : R Name := do
  let i ← lift "a name index" j.nat
  match (← get).names[i]? with
  | some n => pure n
  | none => throw s!"name {i} before its line"

private def levelAt (j : J) : R Level := do
  let i ← lift "a level index" j.nat
  match (← get).levels[i]? with
  | some l => pure l
  | none => throw s!"level {i} before its line"

private def exprAt (j : J) : R Expr := do
  let i ← lift "an expression index" j.nat
  match (← get).exprs[i]? with
  | some e => pure e
  | none => throw s!"expression {i} before its line"

private def namesAt (j : J) : R (List Name) := do
  let xs ← lift "a list of names" j.items
  let mut out : Array Name := #[]
  for x in xs do out := out.push (← nameAt x)
  return out.toList

private def nextIndex (j : J) (want : Nat) (kind : String) : R Unit := do
  let i ← lift s!"the {kind} index" j.nat
  unless i == want do throw s!"{kind} {i} where the next is {want}"

private def binder (j : J) : R BinderInfo := do
  match ← lift "a binder kind" j.text with
  | "default" => pure .default
  | "implicit" => pure .implicit
  | "strictImplicit" => pure .strictImplicit
  | "instImplicit" => pure .instImplicit
  | s => throw s!"binder kind {s}"

/-- A natural number literal: decimal digits, no leading zero. -/
private def decimalLiteral (s : String) : R Nat := do
  let cs := s.toList
  if cs.isEmpty then throw "an empty natural number literal"
  if cs.length > 1 && cs.head! == '0' then throw "a natural number literal with a leading zero"
  let mut n := 0
  for c in cs do
    unless '0' ≤ c && c ≤ '9' do throw "a natural number literal with a character other than a digit"
    n := n * 10 + (c.toNat - '0'.toNat)
  return n

private def readName (j : J) (ks : Array String) : R Unit := do
  let t := (← get).names.size
  let n ← match ks with
    | #["in", "str"] => do
      let vs ← lift "a name line" (j.exactly ["in", "str"] "a name line")
      nextIndex vs[0]! t "name"
      let p ← lift "a str name" (vs[1]!.exactly ["pre", "str"] "a str name")
      pure (Name.str (← nameAt p[0]!) (← lift "a name part" p[1]!.text))
    | _ => do
      let vs ← lift "a name line" (j.exactly ["in", "num"] "a name line")
      nextIndex vs[0]! t "name"
      let p ← lift "a num name" (vs[1]!.exactly ["i", "pre"] "a num name")
      pure (Name.num (← nameAt p[1]!) (← lift "a name part" p[0]!.nat))
  modify fun s => { s with names := s.names.push n }

private def readLevel (j : J) (ks : Array String) : R Unit := do
  let t := (← get).levels.size
  let kind := ks[1]!
  let vs ← lift "a level line" (j.exactly ["il", kind] "a level line")
  nextIndex vs[0]! t "level"
  let two : R (Level × Level) := do
    let xs ← lift s!"a {kind} level" vs[1]!.items
    unless xs.size == 2 do throw s!"a {kind} level with {xs.size} levels"
    pure ((← levelAt xs[0]!), (← levelAt xs[1]!))
  let l ← match kind with
    | "succ" => do pure (Level.succ (← levelAt vs[1]!))
    | "max" => do let (a, b) ← two; pure (Level.max a b)
    | "imax" => do let (a, b) ← two; pure (Level.imax a b)
    | "param" => do pure (Level.param (← nameAt vs[1]!))
    | _ => throw s!"a level of kind {kind}"
  modify fun s => { s with levels := s.levels.push l }

private def readExpr (j : J) (ks : Array String) : R Unit := do
  let t := (← get).exprs.size
  -- The index key is `ie`; the kind is the other key.
  let kind := if ks[0]! == "ie" then ks[1]! else ks[0]!
  let vs ← lift "an expression line" (j.exactly ks.toList "an expression line")
  let (iv, kv) := if ks[0]! == "ie" then (vs[0]!, vs[1]!) else (vs[1]!, vs[0]!)
  nextIndex iv t "expression"
  let e ← match kind with
    | "bvar" => do pure (Expr.bvar (← lift "bvar" kv.nat))
    | "sort" => do pure (Expr.sort (← levelAt kv))
    | "const" => do
      let o ← lift "const" (kv.exactly ["name", "us"] "const")
      let us ← lift "const levels" o[1]!.items
      let mut ls : Array Level := #[]
      for u in us do ls := ls.push (← levelAt u)
      pure (Expr.const (← nameAt o[0]!) ls.toList)
    | "app" => do
      let o ← lift "app" (kv.exactly ["arg", "fn"] "app")
      pure (Expr.app (← exprAt o[1]!) (← exprAt o[0]!))
    | "lam" => do
      let o ← lift "lam" (kv.exactly ["binderInfo", "body", "name", "type"] "lam")
      pure (Expr.lam (← nameAt o[2]!) (← exprAt o[3]!) (← exprAt o[1]!) (← binder o[0]!))
    | "forallE" => do
      let o ← lift "forallE" (kv.exactly ["binderInfo", "body", "name", "type"] "forallE")
      pure (Expr.forallE (← nameAt o[2]!) (← exprAt o[3]!) (← exprAt o[1]!) (← binder o[0]!))
    | "letE" => do
      let o ← lift "letE" (kv.exactly ["body", "name", "nondep", "type", "value"] "letE")
      if ← lift "nondep" o[2]!.flag then throw "a let marked non-dependent, which the canonical form does not have"
      pure (Expr.letE (← nameAt o[1]!) (← exprAt o[3]!) (← exprAt o[4]!) (← exprAt o[0]!) false)
    | "natVal" => do pure (Expr.lit (.natVal (← decimalLiteral (← lift "natVal" kv.text))))
    | "strVal" => do pure (Expr.lit (.strVal (← lift "strVal" kv.text)))
    | "proj" => do
      let o ← lift "proj" (kv.exactly ["idx", "struct", "typeName"] "proj")
      pure (Expr.proj (← nameAt o[2]!) (← lift "proj index" o[0]!.nat) (← exprAt o[1]!))
    | k => throw s!"an expression of kind {k}, which the canonical form does not have"
  modify fun s => { s with exprs := s.exprs.push e }

private def notUnsafe (j : J) (n : Name) : R Unit := do
  if ← lift "isUnsafe" j.flag then throw s!"{n} is unsafe, which the export input does not check"

private def readType (j : J) : R InductiveVal := do
  let o ← lift "an inductive type" (j.exactly ["all", "ctors", "isRec", "isReflexive", "isUnsafe",
    "levelParams", "name", "numIndices", "numNested", "numParams", "type"] "an inductive type")
  let name ← nameAt o[6]!
  notUnsafe o[4]! name
  let levelParams ← namesAt o[5]!
  let type ← exprAt o[10]!
  let all ← namesAt o[0]!
  let ctors ← namesAt o[1]!
  let isRec ← lift "isRec" o[2]!.flag
  let isReflexive ← lift "isReflexive" o[3]!.flag
  let numIndices ← lift "numIndices" o[7]!.nat
  let numNested ← lift "numNested" o[8]!.nat
  let numParams ← lift "numParams" o[9]!.nat
  let c : ConstantVal := { name, levelParams, type }
  return { toConstantVal := c, numParams, numIndices, all, ctors, numNested, isRec, isUnsafe := false, isReflexive }

private def readCtor (j : J) : R ConstructorVal := do
  let o ← lift "a constructor" (j.exactly ["cidx", "induct", "isUnsafe", "levelParams", "name",
    "numFields", "numParams", "type"] "a constructor")
  let name ← nameAt o[4]!
  notUnsafe o[2]! name
  let levelParams ← namesAt o[3]!
  let type ← exprAt o[7]!
  let induct ← nameAt o[1]!
  let cidx ← lift "cidx" o[0]!.nat
  let numParams ← lift "numParams" o[6]!.nat
  let numFields ← lift "numFields" o[5]!.nat
  let c : ConstantVal := { name, levelParams, type }
  return { toConstantVal := c, induct, cidx, numParams, numFields, isUnsafe := false }

private def readRule (j : J) : R RecursorRule := do
  let o ← lift "a recursor rule" (j.exactly ["ctor", "nfields", "rhs"] "a recursor rule")
  let ctor ← nameAt o[0]!
  let nfields ← lift "nfields" o[1]!.nat
  let rhs ← exprAt o[2]!
  return { ctor, nfields, rhs }

private def readRec (j : J) : R RecursorVal := do
  let o ← lift "a recursor" (j.exactly ["all", "isUnsafe", "k", "levelParams", "name", "numIndices",
    "numMinors", "numMotives", "numParams", "rules", "type"] "a recursor")
  let name ← nameAt o[4]!
  notUnsafe o[1]! name
  let levelParams ← namesAt o[3]!
  let type ← exprAt o[10]!
  let all ← namesAt o[0]!
  let numParams ← lift "numParams" o[8]!.nat
  let numIndices ← lift "numIndices" o[5]!.nat
  let numMotives ← lift "numMotives" o[7]!.nat
  let numMinors ← lift "numMinors" o[6]!.nat
  let mut rules : Array RecursorRule := #[]
  for r in (← lift "rules" o[9]!.items) do rules := rules.push (← readRule r)
  let k ← lift "k" o[2]!.flag
  let c : ConstantVal := { name, levelParams, type }
  return { toConstantVal := c, all, numParams, numIndices, numMotives, numMinors, rules := rules.toList, k,
           isUnsafe := false }

/-- What both kernels need of a block before they look its members up by name: the block's types
name each other in `all`, in order, with one universe parameter list, parameter count and nested
count; the constructors are the types' constructors, type by type, each naming its type; the
recursors are the block's, in order (`blockRecursors`), each naming the block's types. -/
def wellFormedBlock (ts : Array InductiveVal) (cs : Array ConstructorVal) (rs : Array RecursorVal) :
    Except String Unit := do
  if ts.isEmpty then throw "an inductive block with no types"
  let first := ts[0]!
  let names := ts.toList.map (·.name)
  let mut expected : Array (Name × Name) := #[]
  for t in ts do
    if t.all != names then throw s!"{t.name} names other types than its block's"
    if t.levelParams != first.levelParams || t.numParams != first.numParams ||
        t.numNested != first.numNested then
      throw s!"{t.name} differs from {first.name} in universe parameters, parameters or nested count"
    for c in t.ctors do expected := expected.push (c, t.name)
  if cs.size != expected.size then throw s!"{first.name}: the constructors are not its types'"
  for k in List.range cs.size do
    let c := cs[k]!
    let (n, ty) := expected[k]!
    if c.name != n || c.induct != ty then
      throw s!"{first.name}: constructor {c.name} where the block has {n} of {ty}"
  let want := blockRecursors ts
  if (rs.map (·.name)) != want then throw s!"{first.name}: the recursors are not {want}"
  for r in rs do
    if r.all != names then throw s!"{r.name} names other types than its block's"

private def readItem (j : J) (ks : Array String) : R Unit := do
  let item ← match ks with
    | #["def"] => do
      let vs ← lift "def" (j.exactly ["def"] "def")
      let o ← lift "def" (vs[0]!.exactly ["all", "hints", "levelParams", "name", "safety", "type", "value"] "def")
      let name ← nameAt o[3]!
      unless (← lift "safety" o[4]!.text) == "safe" do
        throw s!"{name} is unsafe or partial, which the export input does not check"
      let levelParams ← namesAt o[2]!
      let type ← exprAt o[5]!
      let value ← exprAt o[6]!
      let hints ← match o[1]! with
        | .str "opaque" => pure ReducibilityHints.opaque
        | .str "abbrev" => pure ReducibilityHints.abbrev
        | h => do
          let r ← lift "hints" (h.exactly ["regular"] "hints")
          let height ← lift "a reducibility height" r[0]!.nat
          unless height < 4294967296 do throw "a reducibility height past 32 bits"
          pure (ReducibilityHints.regular height.toUInt32)
      let all ← namesAt o[0]!
      let c : ConstantVal := { name, levelParams, type }
      let v : DefinitionVal := { toConstantVal := c, value, hints, safety := .safe, all }
      pure (Item.defn v)
    | #["thm"] => do
      let vs ← lift "thm" (j.exactly ["thm"] "thm")
      let o ← lift "thm" (vs[0]!.exactly ["all", "levelParams", "name", "type", "value"] "thm")
      let name ← nameAt o[2]!
      let levelParams ← namesAt o[1]!
      let type ← exprAt o[3]!
      let value ← exprAt o[4]!
      let all ← namesAt o[0]!
      let c : ConstantVal := { name, levelParams, type }
      let v : TheoremVal := { toConstantVal := c, value, all }
      pure (Item.thm v)
    | #["opaque"] => do
      let vs ← lift "opaque" (j.exactly ["opaque"] "opaque")
      let o ← lift "opaque" (vs[0]!.exactly ["all", "isUnsafe", "levelParams", "name", "type", "value"] "opaque")
      let name ← nameAt o[3]!
      notUnsafe o[1]! name
      let levelParams ← namesAt o[2]!
      let type ← exprAt o[4]!
      let value ← exprAt o[5]!
      let all ← namesAt o[0]!
      let c : ConstantVal := { name, levelParams, type }
      let v : OpaqueVal := { toConstantVal := c, value, isUnsafe := false, all }
      pure (Item.opaq v)
    | #["inductive"] => do
      let vs ← lift "inductive" (j.exactly ["inductive"] "inductive")
      let o ← lift "inductive" (vs[0]!.exactly ["ctors", "recs", "types"] "inductive")
      let mut ts : Array InductiveVal := #[]
      for x in (← lift "types" o[2]!.items) do ts := ts.push (← readType x)
      let mut cs : Array ConstructorVal := #[]
      for x in (← lift "ctors" o[0]!.items) do cs := cs.push (← readCtor x)
      let mut rs : Array RecursorVal := #[]
      for x in (← lift "recs" o[1]!.items) do rs := rs.push (← readRec x)
      lift "an inductive block" (wellFormedBlock ts cs rs)
      pure (Item.block ts cs rs)
    | _ => throw s!"a line with the keys {ks}, which no line of the canonical form has"
  modify fun s => { s with items := s.items.push item }

private def readOne (line : String) : R Unit := do
  let j ← lift "not a line of the canonical form" (parseLine line)
  let ks := j.keys
  if ks.size == 2 && ks[0]! == "in" then readName j ks
  else if ks.size == 2 && ks[0]! == "il" then readLevel j ks
  else if ks.size == 2 && (ks[0]! == "ie" || ks[1]! == "ie") then readExpr j ks
  else readItem j ks

/-- The declaration lines of one unit, in order. Line 1 must be `metaLine`. -/
def readUnit (lines : Array String) : Except String (Array Item) := do
  unless lines.size > 0 && lines[0]! == metaLine do
    throw s!"line 1 is not {metaLine}"
  let mut t : Tables := {}
  for k in List.range lines.size do
    if k == 0 then continue
    match (readOne lines[k]!).run t with
    | .ok ((), t') => t := t'
    | .error e => throw s!"line {k + 1}: {e}"
  if t.items.isEmpty then throw "a unit with no declaration"
  return t.items

/-! ## Writing -/

/-- An expression as the canonical form shares it: equal as `Expr.equal` sees it. -/
structure Shared where
  e : Expr

instance : BEq Shared := ⟨fun a b => a.e.equal b.e⟩
instance : Hashable Shared := ⟨fun a => hash a.e⟩

structure Out where
  names : Std.HashMap Name Nat := {}
  levels : Std.HashMap Level Nat := {}
  exprs : Std.HashMap Shared Nat := {}
  lines : Array String := #[]

abbrev W := StateT Out (Except String)

private def line (s : String) : W Unit := modify fun o => { o with lines := o.lines.push s }

private def num (n : Nat) : String := toString n

private def list (xs : List Nat) : String := "[" ++ String.intercalate "," (xs.map num) ++ "]"

partial def putName (n : Name) : W Nat := do
  match n with
  | .anonymous => return 0
  | .str p s =>
    if let some i := (← get).names[n]? then return i
    let pi ← putName p
    let i := (← get).names.size + 1
    line ("{\"in\":" ++ num i ++ ",\"str\":{\"pre\":" ++ num pi ++ ",\"str\":" ++ quote s ++ "}}")
    modify fun o => { o with names := o.names.insert n i }
    return i
  | .num p k =>
    if let some i := (← get).names[n]? then return i
    let pi ← putName p
    let i := (← get).names.size + 1
    line ("{\"in\":" ++ num i ++ ",\"num\":{\"i\":" ++ num k ++ ",\"pre\":" ++ num pi ++ "}}")
    modify fun o => { o with names := o.names.insert n i }
    return i

partial def putLevel (l : Level) : W Nat := do
  match l with
  | .zero => return 0
  | .mvar _ => throw "a universe metavariable"
  | _ =>
    if let some i := (← get).levels[l]? then return i
    let body ← match l with
      | .succ a => do pure ("\"succ\":" ++ num (← putLevel a))
      | .max a b => do
        let x ← putLevel a
        let y ← putLevel b
        pure ("\"max\":" ++ list [x, y])
      | .imax a b => do
        let x ← putLevel a
        let y ← putLevel b
        pure ("\"imax\":" ++ list [x, y])
      | .param n => do pure ("\"param\":" ++ num (← putName n))
      | _ => throw "unreachable level"
    let i := (← get).levels.size + 1
    line ("{\"il\":" ++ num i ++ "," ++ body ++ "}")
    modify fun o => { o with levels := o.levels.insert l i }
    return i

private def binderWord : BinderInfo → String
  | .default => "default"
  | .implicit => "implicit"
  | .strictImplicit => "strictImplicit"
  | .instImplicit => "instImplicit"

partial def putExpr (e : Expr) : W Nat := do
  if let some i := (← get).exprs[(⟨e⟩ : Shared)]? then return i
  -- `ie` sorts before every kind key but `app`, `bvar`, `const` and `forallE`.
  let (before, body) ← match e with
    | .bvar k => pure (true, "\"bvar\":" ++ num k)
    | .sort u => do pure (false, "\"sort\":" ++ num (← putLevel u))
    | .const n us => do
      let ni ← putName n
      let mut ls : Array Nat := #[]
      for u in us do ls := ls.push (← putLevel u)
      pure (true, "\"const\":{\"name\":" ++ num ni ++ ",\"us\":" ++ list ls.toList ++ "}")
    | .app f a => do
      let fi ← putExpr f
      let ai ← putExpr a
      pure (true, "\"app\":{\"arg\":" ++ num ai ++ ",\"fn\":" ++ num fi ++ "}")
    | .lam n t b bi => do
      let ni ← putName n
      let ti ← putExpr t
      let bj ← putExpr b
      pure (false, "\"lam\":{\"binderInfo\":" ++ quote (binderWord bi) ++ ",\"body\":" ++ num bj ++
        ",\"name\":" ++ num ni ++ ",\"type\":" ++ num ti ++ "}")
    | .forallE n t b bi => do
      let ni ← putName n
      let ti ← putExpr t
      let bj ← putExpr b
      pure (true, "\"forallE\":{\"binderInfo\":" ++ quote (binderWord bi) ++ ",\"body\":" ++ num bj ++
        ",\"name\":" ++ num ni ++ ",\"type\":" ++ num ti ++ "}")
    | .letE n t v b _ => do
      let ni ← putName n
      let ti ← putExpr t
      let vi ← putExpr v
      let bj ← putExpr b
      pure (false, "\"letE\":{\"body\":" ++ num bj ++ ",\"name\":" ++ num ni ++ ",\"nondep\":false,\"type\":" ++
        num ti ++ ",\"value\":" ++ num vi ++ "}")
    | .lit (.natVal k) => pure (false, "\"natVal\":" ++ quote (toString k))
    | .lit (.strVal s) => pure (false, "\"strVal\":" ++ quote s)
    | .proj tn k s => do
      let ti ← putName tn
      let si ← putExpr s
      pure (false, "\"proj\":{\"idx\":" ++ num k ++ ",\"struct\":" ++ num si ++ ",\"typeName\":" ++ num ti ++ "}")
    | .mdata .. => throw "metadata, which the canonical form leaves out"
    | .fvar .. | .mvar .. => throw "a free variable or a metavariable"
  let i := (← get).exprs.size
  let ie := "\"ie\":" ++ num i
  line (if before then "{" ++ body ++ "," ++ ie ++ "}" else "{" ++ ie ++ "," ++ body ++ "}")
  modify fun o => { o with exprs := o.exprs.insert ⟨e⟩ i }
  return i

private def putNames (ns : List Name) : W String := do
  let mut is : Array Nat := #[]
  for n in ns do is := is.push (← putName n)
  return list is.toList

private def flag (b : Bool) : String := if b then "true" else "false"

/-- The walk of one declaration line (docs/export-format.md, "The canonical form"). -/
def putItem : Item → W Unit
  | .defn v => do
    let n ← putName v.name
    let ps ← putNames v.levelParams
    let t ← putExpr v.type
    let x ← putExpr v.value
    let all ← putNames v.all
    let hints := match v.hints with
      | .opaque => "\"opaque\""
      | .abbrev => "\"abbrev\""
      | .regular h => "{\"regular\":" ++ num h.toNat ++ "}"
    let safety := match v.safety with
      | .safe => "safe"
      | .unsafe => "unsafe"
      | .partial => "partial"
    line ("{\"def\":{\"all\":" ++ all ++ ",\"hints\":" ++ hints ++ ",\"levelParams\":" ++ ps ++ ",\"name\":" ++
      num n ++ ",\"safety\":" ++ quote safety ++ ",\"type\":" ++ num t ++ ",\"value\":" ++ num x ++ "}}")
  | .thm v => do
    let n ← putName v.name
    let ps ← putNames v.levelParams
    let t ← putExpr v.type
    let x ← putExpr v.value
    let all ← putNames v.all
    line ("{\"thm\":{\"all\":" ++ all ++ ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ num n ++ ",\"type\":" ++
      num t ++ ",\"value\":" ++ num x ++ "}}")
  | .opaq v => do
    let n ← putName v.name
    let ps ← putNames v.levelParams
    let t ← putExpr v.type
    let x ← putExpr v.value
    let all ← putNames v.all
    line ("{\"opaque\":{\"all\":" ++ all ++ ",\"isUnsafe\":" ++ flag v.isUnsafe ++ ",\"levelParams\":" ++ ps ++
      ",\"name\":" ++ num n ++ ",\"type\":" ++ num t ++ ",\"value\":" ++ num x ++ "}}")
  | .block ts cs rs => do
    let mut types : Array String := #[]
    for v in ts do
      let n ← putName v.name
      let ps ← putNames v.levelParams
      let t ← putExpr v.type
      let all ← putNames v.all
      let ctors ← putNames v.ctors
      types := types.push ("{\"all\":" ++ all ++ ",\"ctors\":" ++ ctors ++ ",\"isRec\":" ++ flag v.isRec ++
        ",\"isReflexive\":" ++ flag v.isReflexive ++ ",\"isUnsafe\":" ++ flag v.isUnsafe ++ ",\"levelParams\":" ++
        ps ++ ",\"name\":" ++ num n ++ ",\"numIndices\":" ++ num v.numIndices ++ ",\"numNested\":" ++
        num v.numNested ++ ",\"numParams\":" ++ num v.numParams ++ ",\"type\":" ++ num t ++ "}")
    let mut ctors : Array String := #[]
    for v in cs do
      let n ← putName v.name
      let ps ← putNames v.levelParams
      let t ← putExpr v.type
      let ind ← putName v.induct
      ctors := ctors.push ("{\"cidx\":" ++ num v.cidx ++ ",\"induct\":" ++ num ind ++ ",\"isUnsafe\":" ++
        flag v.isUnsafe ++ ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ num n ++ ",\"numFields\":" ++
        num v.numFields ++ ",\"numParams\":" ++ num v.numParams ++ ",\"type\":" ++ num t ++ "}")
    let mut recs : Array String := #[]
    for v in rs do
      let n ← putName v.name
      let ps ← putNames v.levelParams
      let t ← putExpr v.type
      let all ← putNames v.all
      let mut rules : Array String := #[]
      for r in v.rules do
        let c ← putName r.ctor
        let rhs ← putExpr r.rhs
        rules := rules.push ("{\"ctor\":" ++ num c ++ ",\"nfields\":" ++ num r.nfields ++ ",\"rhs\":" ++ num rhs ++ "}")
      recs := recs.push ("{\"all\":" ++ all ++ ",\"isUnsafe\":" ++ flag v.isUnsafe ++ ",\"k\":" ++ flag v.k ++
        ",\"levelParams\":" ++ ps ++ ",\"name\":" ++ num n ++ ",\"numIndices\":" ++ num v.numIndices ++
        ",\"numMinors\":" ++ num v.numMinors ++ ",\"numMotives\":" ++ num v.numMotives ++ ",\"numParams\":" ++
        num v.numParams ++ ",\"rules\":[" ++ String.intercalate "," rules.toList ++ "],\"type\":" ++ num t ++ "}")
    line ("{\"inductive\":{\"ctors\":[" ++ String.intercalate "," ctors.toList ++ "],\"recs\":[" ++
      String.intercalate "," recs.toList ++ "],\"types\":[" ++ String.intercalate "," types.toList ++ "]}}")

/-- One unit's lines: `metaLine`, then each declaration's walk. -/
def writeUnit (items : Array Item) : Except String (Array String) := do
  let ((), o) ← (items.forM putItem).run { lines := #[metaLine] }
  return o.lines

/-! ## The kernel input -/

structure Unit' where
  kind : String
  copies : Array Nat
  lines : Array String

structure KernelInput where
  imports : Array Name
  units : Array Unit'

private def moduleJson (n : Name) : String :=
  "[" ++ String.intercalate "," (n.components.map fun c => match c with
    | .str _ s => quote s
    | _ => "\"\"") ++ "]"

def inputHeader (imports : Array Name) (units : Nat) : String :=
  "{\"format\":\"qed.kernel-input/v1\",\"imports\":[" ++ String.intercalate "," (imports.toList.map moduleJson) ++
    "],\"units\":" ++ num units ++ "}"

def unitHeader (kind : String) (copies : Array Nat) (lines : Nat) : String :=
  "{\"copies\":" ++ list copies.toList ++ ",\"form\":\"qed.canonical-export/v1\",\"kind\":" ++ quote kind ++
    ",\"lines\":" ++ num lines ++ "}"

/-- The lines of the input bytes from `i`: UTF-8, each ended by a line feed. -/
partial def splitInput (b : ByteArray) (i start : Nat) (out : Array String) : Except String (Array String) :=
  if i == b.size then
    if start == b.size then .ok out else .error "the input does not end with a line feed"
  else if b.get! i == 10 then
    match String.fromUTF8? (b.extract start i) with
    | some s => splitInput b (i + 1) (i + 1) (out.push s)
    | none => .error s!"line {out.size + 1} is not UTF-8"
  else splitInput b (i + 1) start out

/-- The kernel input: its header, then each unit's header and lines: `entries` units, then at
least one `submission` unit. -/
def readInput (ls : Array String) : Except String KernelInput := do
  unless ls.size > 0 do throw "an empty input"
  let h ← (parseLine ls[0]!).bind (·.exactly ["format", "imports", "units"] "the header")
  unless (← h[0]!.text) == "qed.kernel-input/v1" do throw "not a qed.kernel-input/v1"
  let mut imports : Array Name := #[]
  for m in (← h[1]!.items) do
    let parts ← m.items
    if parts.isEmpty then throw "a module name with no parts"
    let mut n := Name.anonymous
    for p in parts do
      let s ← p.text
      if s.isEmpty then throw "a module name with an empty part"
      n := .str n s
    imports := imports.push n
  let count ← h[2]!.nat
  if count == 0 then throw "an input with no units"
  unless inputHeader imports count == ls[0]! do throw "the header is not spelled canonically"
  let mut pos := 1
  let mut units : Array Unit' := #[]
  for k in List.range count do
    unless pos < ls.size do throw s!"unit {k + 1} has no header"
    let u ← (parseLine ls[pos]!).bind (·.exactly ["copies", "form", "kind", "lines"] s!"the header of unit {k + 1}")
    unless (← u[1]!.text) == "qed.canonical-export/v1" do throw s!"unit {k + 1} is in another form"
    let kind ← u[2]!.text
    unless kind == "submission" || kind == "entries" do throw s!"unit {k + 1} is of kind {kind}"
    if kind == "entries" && units.any (·.kind == "submission") then
      throw s!"unit {k + 1}: entries after the submission began"
    if k + 1 == count && kind != "submission" then throw s!"the last unit, {k + 1}, is not the submission's"
    let mut copies : Array Nat := #[]
    for c in (← u[0]!.items) do copies := copies.push (← c.nat)
    let n ← u[3]!.nat
    unless pos + 1 + n ≤ ls.size do throw s!"unit {k + 1} has fewer lines than its header says"
    units := units.push { kind, copies, lines := ls.extract (pos + 1) (pos + 1 + n) }
    pos := pos + 1 + n
  unless pos == ls.size do throw "lines after the last unit"
  return { imports, units }

end QedLean4leanForm
