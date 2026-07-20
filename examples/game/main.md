# Simple TUI Rogue-like game.

## State
- naturalc has no global variables: the player's (x, y) position is a pair
  of local variables owned by `main`'s loop, not stored anywhere else
- every call that can move the player takes the current (x, y) as
  parameters and returns the updated (x, y); `main` reassigns its locals
  from the return value each iteration

## Main
### Setup
- place (player)[player.md] on the center of the map, store as local
  `player_x`, `player_y`

## Game Loop
### Input Handling
* handle only one character per time, no enter needed
- (player)[player.md] defines how players should act based on key press;
  call it with the key and the current `player_x`, `player_y`, and
  overwrite both locals with the (x, y) it returns
- the program should poll key press 20 times per seconds.

### Rendering
- clear terminal
- map, passing the current `player_x`, `player_y` so the player can be
  drawn on top of it
** EACH LINE SHOULD END IN CRLF **

