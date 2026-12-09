/- Compute stock Lake binary hashes of an explicit frozen file list. The trusted controller
   supplies the request and root, and independently measures SHA-256 and length. A producer
   trace is hashed as its original bytes, not as a Lake output/cache identity. -/
import Lake.Build.Trace

open Lean

def main (args : List String) : IO UInt32 := do
  unless Lean.githash == "819816b2e0a3bf405af45ae5c7af2491d8f5bee6" do
    throw <| IO.userError "Lake file hash helper requires the exact Lean commit"
  let [root, request] := args | throw <| IO.userError "expected a frozen root and file-list request"
  let raw ← IO.FS.readFile request
  let json ← IO.ofExcept <| Json.parse raw
  let paths : Array String ← IO.ofExcept <| fromJson? json
  unless paths.size > 0 && paths.size <= 65536 do
    throw <| IO.userError "unsupported producer file count"
  let mut files := #[]
  for path in paths do
    let bytes ← IO.FS.readBinFile (System.FilePath.mk root / path)
    unless bytes.size > 0 && bytes.size <= 67108864 do
      throw <| IO.userError "unsupported producer file size"
    -- This is exactly Lake.computeBinFileHash's `Hash.ofByteArray` operation.
    files := files.push <| Json.mkObj [
      ("path", toJson path), ("bytes", toJson bytes.size),
      ("lake_hash", toJson (Lake.Hash.ofByteArray bytes).hex)]
  IO.println <| (Json.mkObj [
    ("schema", toJson "qed.lake-binary-file-hash/v1"),
    ("lean_githash", toJson Lean.githash), ("files", .arr files)]).compress
  return 0
