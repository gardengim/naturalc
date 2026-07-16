# Point (struct)
## fields
- x (integer)
- y (integer)

# Line (struct)
## fields
- start (Point)
- end (Point)
- weights (list of 2 integers)

# make_point (function)
## arguments
- x (integer)
- y (integer)
## behavior
builds and returns a Point with the given x and y.

# main (function)
## behavior
build a Point at (3, 4) by calling make_point, and print its x and y coordinates, one per line.

build a Line whose start is that point, whose end is a Point at (0, 0), and whose weights are [1, 2].

print the x coordinate of the line's start point.

return 0.
