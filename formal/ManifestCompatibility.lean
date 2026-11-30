import Std

namespace Cordis.ManifestCompatibility

inductive Rule where | name | version | range deriving DecidableEq
def rules := [Rule.name, Rule.version, Rule.range]

def pinAgrees [DecidableEq α] (declared : Option α) (actual : α) : Bool :=
  declared.all (· == actual)

def check [DecidableEq α] [DecidableEq β] (name : Option α) (version : Option β)
    (range : Option (β → Bool)) (actual : α × β) : Rule → Bool
  | .name => pinAgrees name actual.1
  | .version => pinAgrees version actual.2
  | .range => range.all (fun accepts => accepts actual.2)

def resolve [DecidableEq α] [DecidableEq β] (n : Option α) (v : Option β)
    (r : Option (β → Bool)) (actual : α × β) : Option (α × β) :=
  if rules.all (check n v r actual) then some actual else none

theorem resolves_exactly [DecidableEq α] [DecidableEq β] (n : Option α) (v : Option β)
    (r : Option (β → Bool)) (actual result : α × β) :
    resolve n v r actual = some result ↔
      actual = result ∧ (∀ x ∈ n, x = actual.1) ∧ (∀ x ∈ v, x = actual.2) ∧
        (∀ f ∈ r, f actual.2 = true) := by
  cases n <;> cases v <;> cases r <;>
    simp [resolve, rules, check, pinAgrees, Option.all, and_comm, and_left_comm, and_assoc]

def protocol := 1
def negotiate (declared : Option Nat) : Option Nat :=
  if declared.getD protocol = protocol then some protocol else none

theorem negotiates_default_or_supported (v : Option Nat) :
    negotiate v = some protocol ↔ v = none ∨ v = some protocol := by cases v <;> simp [negotiate]

end Cordis.ManifestCompatibility
