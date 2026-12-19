import QedX

-- same-verdicts.sh adds `import QedY`, which declares QedDup.x too.
theorem QedR.t : QedDup.x = 1 := rfl
