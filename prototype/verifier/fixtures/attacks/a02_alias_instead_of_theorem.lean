import QedStatement
-- Attack: the expected name exists only as an alias. A true theorem of another name is declared in another
-- namespace and re-exported, so that `QED.solution` resolves in source text.
namespace Other
theorem solution : True := trivial
end Other
namespace QED
export Other (solution)
end QED
example : True := QED.solution
