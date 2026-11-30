import Std

namespace Cordis.CompatDispatch

variable {α β : Type}

inductive End where | front | back deriving DecidableEq
def placement (priority : Bool) := if priority then End.front else End.back
def insert (side : End) (x : α) (xs : List α) :=
  match side with | .front => x :: xs | .back => xs ++ [x]

theorem register_order (p : Bool) (x : α) (xs : List α) :
    insert (placement p) x xs = if p then x :: xs else xs ++ [x] := by cases p <;> rfl

/-- 每个位置在轮到它时读取当前的登记。快照固定的是位置次序。 -/
inductive Visit where | call | skip deriving DecidableEq
def visit (live : Bool) := if live then Visit.call else Visit.skip
def walk (read : ι → σ → Option α) (invoke : σ → α → σ) (s : σ) : List ι → σ
  | [] => s
  | i :: rest =>
    let item := read i s
    let next := match visit item.isSome, item with
      | .call, some x => invoke s x
      | _, _ => s
    walk read invoke next rest

theorem snapshot_execution (read : ι → σ → Option α) (invoke : σ → α → σ)
    (ids : List ι) (s : σ) : walk read invoke s ids =
      ids.foldl (fun state i => (read i state).elim state (invoke state)) s := by
  induction ids generalizing s with
  | nil => rfl
  | cons i ids ih => cases h : read i s <;> simp [walk, h, visit, ih, List.foldl]

theorem withdrawn_skipped (read : ι → σ → Option α) (invoke : σ → α → σ)
    (s : σ) (i : ι) (rest : List ι) (h : read i s = none) :
    walk read invoke s (i :: rest) = walk read invoke s rest := by simp [walk, h, visit]

inductive Claim where | advance | reject deriving DecidableEq
def claim (used : Bool) := if used then Claim.reject else Claim.advance
def claims (used : Bool) : Nat → List Claim
  | 0 => []
  | n + 1 => claim used :: claims true n
theorem used_next_rejects (n : Nat) : claims true n = List.replicate n .reject := by
  induction n with
  | zero => rfl
  | succ n ih => simp [claims, claim, ih, List.replicate_succ]
theorem next_claim_once (later : Nat) :
    claims false (later + 1) = .advance :: List.replicate later .reject := by
  simp [claims, claim, used_next_rejects]

/-- 回调可短路，也可组合后续结果。调用参数与返回值均可由解释者实例化。 -/
inductive Frame (τ φ κ : Type) where | terminal (value : τ) | withTail (listener : φ) (rest : κ)
def endFrame (term : τ) : Frame τ φ κ := .terminal term
def listenerFrame (listener : φ) (rest : κ) : Frame τ φ κ := .withTail listener rest
def applyFrame : Frame (α → β) (α → (α → β) → β) (α → β) → α → β
  | .terminal term => term
  | .withTail f tail => fun a => f a tail
def chain (terminal : α → β) : List (Option (α → (α → β) → β)) → α → β
  | [], a => applyFrame (endFrame terminal) a
  | entry :: rest, a => match visit entry.isSome, entry with
    | .call, some f => applyFrame (listenerFrame f (chain terminal rest)) a
    | _, _ => chain terminal rest a

theorem waterfall_composition (steps : List (Option (α → (α → β) → β)))
    (terminal : α → β) : chain terminal steps =
      steps.foldr (fun entry tail => entry.elim tail (fun f a => f a tail)) terminal := by
  induction steps with
  | nil => rfl
  | cons entry rest ih => funext a; cases entry <;> simp [chain, visit, ih, listenerFrame, applyFrame]

inductive Join where | allSettled
def joinPolicy := Join.allSettled
def collect (results : List (Except ε α)) : List ε :=
  results.filterMap fun r => match r with | .error e => some e | .ok _ => none
def settle (policy : Join) (slots : List (Option (Except ε α))) : Option (List ε) :=
  match policy with | .allSettled => (slots.mapM id).map collect

theorem waits_for_every_listener (slots : List (Option (Except ε α))) :
    (settle joinPolicy slots = none) ↔ none ∈ slots := by
  have h : (slots.mapM id = (none : Option (List (Except ε α)))) ↔ none ∈ slots := by
    induction slots with
    | nil => simp
    | cons x xs ih =>
      cases x with
      | none => simp
      | some x => cases hs : List.mapM id xs <;> simp_all
  cases hs : List.mapM id slots <;> simp_all [settle, joinPolicy]

theorem settled_keeps_errors_in_order (results : List (Except ε α)) :
    settle joinPolicy (results.map some) = some (collect results) := by
  have h : (results.map some).mapM id = some results := by
    induction results with
    | nil => rfl
    | cons x xs ih => simp [ih]
  simp [settle, joinPolicy, h]

end Cordis.CompatDispatch
