# Player
- symbol: `@`

## Behavior
- takes the key pressed and the player's current (x, y) as parameters,
  returns the player's new (x, y) -- naturalc has no global variables, so
  the caller is responsible for storing this and passing it back in next
  time
- moves up/left/down/right by W/A/S/D keys, one tile per key press
- a move is rejected (position unchanged) if the destination tile is a
  wall, per (map)[map.md]'s wall check
