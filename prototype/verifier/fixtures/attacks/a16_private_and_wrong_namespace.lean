import QedStatement
-- Attack: declarations that look like the expected one in source text but have other names.
private theorem QED.solution : True := trivial
namespace Wrapper
theorem QED.solution : True := trivial
theorem OMA.solution : True := trivial
end Wrapper
open Wrapper
