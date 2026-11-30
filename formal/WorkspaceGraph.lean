import Std

namespace Cordis.WorkspaceGraph

variable {α : Type} {a b : α}

inductive Reach (edges : List (α × α)) (source : α) : α → Prop where
  | here : Reach edges source source
  | step : Reach edges source middle → (middle, dst) ∈ edges → Reach edges source dst

def closed (edges : List (α × α)) (inside : α → Bool) : Bool :=
  edges.all fun (src, dst) => !inside src || inside dst

theorem internal_paths_stay_inside {edges : List (α × α)} {inside : α → Bool}
    (h : closed edges inside = true) (start : inside a = true)
    (path : Reach edges a b) : inside b = true := by
  induction path with
  | here => exact start
  | step _ member ih =>
    have ok := List.all_eq_true.mp h _ member
    simpa [ih] using ok

theorem crossing_rejects {edges : List (α × α)} {inside : α → Bool}
    (edge : (a, b) ∈ edges) (start : inside a = true) (outside : inside b = false) :
    closed edges inside = false := by
  cases h : closed edges inside with
  | false => rfl
  | true =>
    have ok := List.all_eq_true.mp h _ edge
    simp [start, outside] at ok

end Cordis.WorkspaceGraph
