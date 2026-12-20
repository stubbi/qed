-- A string literal with a NUL, quotes, a backslash, guillemets, a tab, a newline and a character
-- outside the Basic Multilingual Plane.
def QedGate.ParseStr.s : String := "a\x00b\"c\\d«»∎\n\t𝔽"
