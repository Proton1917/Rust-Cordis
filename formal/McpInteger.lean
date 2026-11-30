import Lean.Data.Json
import Std.Tactic

namespace Cordis.McpInteger

abbrev Decimal := Lean.JsonNumber
def unit (d : Decimal) : Int := 10 ^ d.exponent
def inRange (x : Int) : Prop := -(2^63) ≤ x ∧ x < 2^63
instance (x : Int) : Decidable (inRange x) := inferInstanceAs (Decidable (_ ∧ _))
def represents (d : Decimal) (x : Int) := d.mantissa = x * unit d

inductive Guard where | range | integral deriving DecidableEq
def guards := [Guard.range, Guard.integral]
def test (d : Decimal) : Guard → Bool
  | .range => decide (-(2^63) * unit d ≤ d.mantissa ∧ d.mantissa ≤ (2^63 - 1) * unit d)
  | .integral => decide (d.mantissa % unit d = 0)

def operand (d : Decimal) : Option Int :=
  if guards.all (test d) then some (d.mantissa / unit d) else none

theorem operand_exact (d : Decimal) (x : Int) :
    operand d = some x ↔ inRange x ∧ represents d x := by
  have pos : 0 < unit d := Int.pow_pos (by decide : (0 : Int) < 10)
  have nz := Int.ne_of_gt pos
  simp only [operand, guards, List.all_cons, List.all_nil, Bool.and_true, Bool.and_eq_true,
    test, decide_eq_true_eq]
  split
  next h =>
    constructor
    · intro hx
      obtain rfl := Option.some.inj hx
      have eq := Int.ediv_mul_cancel_of_emod_eq_zero h.2
      refine ⟨⟨?_, ?_⟩, eq.symm⟩
      · apply Int.le_of_mul_le_mul_right (a := unit d) _ pos
        rw [eq]
        exact h.1.1
      · have hle : d.mantissa / unit d ≤ 2^63 - 1 := by
          apply Int.le_of_mul_le_mul_right (a := unit d) _ pos
          rw [eq]
          exact h.1.2
        omega
    · rintro ⟨_, hx⟩
      simp [represents] at hx
      rw [hx, Int.mul_ediv_cancel _ nz]
  next h =>
    constructor
    · simp
    · rintro ⟨⟨lo, hi⟩, hx⟩
      apply False.elim
      apply h
      change d.mantissa = x * unit d at hx
      rw [hx]
      exact ⟨⟨Int.mul_le_mul_of_nonneg_right lo (Int.le_of_lt pos),
        Int.mul_le_mul_of_nonneg_right (by omega) (Int.le_of_lt pos)⟩, by simp⟩

inductive Field where | a | b
inductive Expr where | input (field : Field) | add (left right : Expr)
def expression := Expr.add (.input .a) (.input .b)
def eval (args : Field → Option Decimal) : Expr → Option Int
  | .input field => (args field).bind operand
  | .add left right => return (← eval args left) + (← eval args right)
def sum (a b : Option Decimal) := eval (fun | .a => a | .b => b) expression

theorem sum_contract (a b : Option Decimal) (z : Int) : sum a b = some z ↔
    ∃ da db x y, a = some da ∧ b = some db ∧ inRange x ∧ represents da x ∧
      inRange y ∧ represents db y ∧ x + y = z := by
  cases a <;> cases b <;> simp [sum, expression, eval, Option.bind_eq_some, operand_exact, and_assoc]

theorem sum_fits_i128 {x y : Int} (hx : inRange x) (hy : inRange y) :
    -(2^127) ≤ x + y ∧ x + y < 2^127 := by unfold inRange at *; omega

end Cordis.McpInteger
