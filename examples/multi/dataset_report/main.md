# main (function)
## arguments
- count (i64) -- a command-line argument, how many numbers to include in the list/array sections below.

## imports
Both functions below are defined in another module (stats.md).
- mean: takes a raw pointer to a buffer of f64 values and an i64 count, returns their average (f64).
- stddev: takes the same buffer, the same count, and the already-computed mean, and returns the standard deviation (f64).

## behavior
Section A -- recursive list: build a linked list holding the integers 1 through `count` (a list is either empty, or a number followed by the rest of the list; use a heap pointer for the "rest" so the list can reference its own type). Walk the list and sum its numbers. Print "List sum: " followed by the sum.

Section B -- array: build a fixed array holding the first 4 powers of two (2, 4, 8, 16) and print each one on its own line.

Section C -- raw memory + cross-module stats: manually allocate a raw buffer big enough for 5 numbers. Write the values 2.5, 3.5, 4.0, 5.5, and 6.0 into it, back to back. Call the imported `mean` function on that buffer to get the average, then call `stddev` with that same average to get the standard deviation. No matter what happens, release the buffer before this section ends. Print "Mean: " followed by the average, then ", StdDev: " followed by the standard deviation, all on one line.

Return 0.
