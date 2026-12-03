/-! Deprecated declarations, as libraries mark a renamed lemma: the attribute with and without a
replacement and a `since` date. `tests/statements.rs` reads them back from the describe lines. -/

/-- The name to use. -/
theorem Dep.new_name (n : Nat) : n + 0 = n := rfl

@[deprecated Dep.new_name (since := "2025-01-15")]
theorem Dep.old_name (n : Nat) : n + 0 = n := Dep.new_name n

@[deprecated (since := "2025-02-01")]
theorem Dep.no_replacement : True := trivial

@[deprecated Dep.new_name]
theorem Dep.no_since (n : Nat) : n + 0 = n := rfl

@[deprecated "Use something else." (since := "2025-04-01")]
theorem Dep.text_only : True := trivial

theorem Dep.plain : True := trivial
