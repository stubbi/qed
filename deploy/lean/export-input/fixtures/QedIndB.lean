-- An inductive type with two constructors. export-verdicts.sh writes it with a recursor rule or a
-- constructor that differs from the one the kernel generates, which both export inputs must fail.
inductive QedB where
  | a
  | b
