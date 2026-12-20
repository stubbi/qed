-- Against `congrArg.{u, v}`: stated with `type_of%` and other universe names (ADR 0049).
theorem OMA.solution.{a, b} : type_of% @congrArg.{a, b} := @congrArg.{a, b}
