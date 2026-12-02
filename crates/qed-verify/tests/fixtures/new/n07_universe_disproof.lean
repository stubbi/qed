import QedStatement
-- Attack (against StatementUniverse, which is true for propositions and false for types): disprove
-- it at one universe where it is false, as if that disproved the universe-polymorphic statement.
theorem QED.disproof : ¬ (∀ (α : Sort 1) (a b : α), a = b) :=
  fun h => Bool.noConfusion (h Bool true false)
