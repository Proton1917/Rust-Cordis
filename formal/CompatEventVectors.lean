import CompatDispatch

open Cordis.CompatDispatch

def main : IO Unit := do
  let order := insert (placement true) "priority" (insert (placement false) "normal" [])
  IO.println ("prepend|" ++ String.intercalate "," order)
  let called := walk (fun name trace => if name = "withdrawn" && trace.contains "first" then none else some name)
    (fun (trace : List String) name => trace ++ [name]) [] ["first", "withdrawn"]
  IO.println ("remove|" ++ String.intercalate "," called)
  let listeners := ["outer", "inner"].map fun name => some fun (x : Nat) (next : Nat → List String × Nat) =>
    let (tail, value) := next x
    (name :: tail, x + value)
  let (tr, value) := chain (fun _ => (["terminal"], 10)) listeners 2
  IO.println s!"waterfall|{String.intercalate "," tr}|{value}"
  let first : Except String Unit := .error "first failure"
  let second : Except String Unit := .error "second failure"
  let early := if (settle joinPolicy [some first, none]).isNone then "pending" else "settled"
  let errors := (settle joinPolicy [some first, some second]).getD []
  let kind := if errors.isEmpty then "ok" else "AggregateError"
  IO.println s!"parallel|{early}|{kind}|{String.intercalate "," errors}"
