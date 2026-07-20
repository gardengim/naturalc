This file is a helper module: it only defines functions for other files to call. It has no top-level behavior of its own and no `main` function.

# mean (function, exported so other modules can call it)
## arguments
- data (a raw pointer to a buffer of f64 values, back to back)
- count (i64) -- how many values are in the buffer
## behavior
Add up all `count` values in the buffer and divide by `count`. Return the average.

# stddev (function, exported so other modules can call it)
## arguments
- data (a raw pointer to a buffer of f64 values, back to back)
- count (i64) -- how many values are in the buffer
- mean_value (f64) -- the already-computed average of those values
## behavior
Compute the population standard deviation: for each value, add up the squared difference from `mean_value`, divide the total by `count`, then take the square root of that (use the native square-root function for this last step). Return the result.
