import Effects

open Cordis.Effects

def main : IO Unit := do
  for cancelled in [false, true] do
    for rejected in [false, true] do
      let result := if rejected then Except.error "error" else Except.ok "cleanup"
      let (early, late) := observeSettlement cancelled result
      IO.println (String.intercalate "|" [toString cancelled, toString rejected,
        String.intercalate "," early, String.intercalate "," late])
