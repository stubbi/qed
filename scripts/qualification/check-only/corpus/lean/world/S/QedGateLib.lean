-- The test library of successor S: `Lib.c` and `Foo.c` change their values, and the library now
-- declares `Foo.bar`, which an entry of E declared first.
def Lib.c : Nat := 2
def Foo.c : Nat := 4
def Foo.bar : Nat := 0
