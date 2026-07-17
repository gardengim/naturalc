# check_positive (function)
## arguments
- n (integer)
## behavior
if n is negative, print "n must not be negative" and exit the whole program immediately with code 1.

otherwise, return n unchanged.

# main (function)
## behavior
call check_positive with 5, store the result, and print it on its own line.

print "after\n" to prove the program kept running.

call check_positive with -3, storing the result (this call should stop the program before anything after it runs).

print "unreachable\n" (this line should never actually print, since the program already exited).

return 0.
