theorem Cmp.extra : 1 + 1 = 2 := rfl

-- The exporter must include unchecked inventory without listing it.
inductive Cmp.InventoryChoice where
  | first
  | second

unsafe def Cmp.runtimeOnly : Nat := 7
