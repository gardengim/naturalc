# Writing naturalc input files

naturalc's front end is an LLM, not a parser -- there is no fixed grammar to
learn. You can write a `.txt` file of plain prose, a `.md` file with
headers and structure, or something in between. This guide covers what the
language can express and a set of guidelines for phrasing input so the
model reliably produces a correct program, drawn from the same rules
naturalc's own system prompt follows.

## Two input styles that both work

**Plain prose** (see `examples/fizzbuzz.txt`):

> For each number from 1 to 15: if it's divisible by both 3 and 5, print
> "FizzBuzz"; otherwise if it's divisible by 3, print "Fizz"; otherwise if
> it's divisible by 5, print "Buzz"; otherwise print the number itself.
> Print each result on its own line.

**Structured pseudocode** (see `examples/shapes.md`, `examples/calculator.md`):

```markdown
# Shape (a kind of thing: either a circle or a rectangle)
## variants
- Circle: radius (float)
- Rectangle: width (float), height (float)

# main (function)
## behavior
build a Circle with radius 2, and print its area
(pi times radius times radius, using 3.14159 for pi) on its own line.
```

Structured pseudocode tends to produce more reliable results for anything
with multiple functions, typed parameters, or named data shapes -- the
headers give the model an unambiguous place to hang each declaration.
Plain prose is fine for a single, linear piece of behavior.

## What the language can express

- **Scalars:** integers, floats, booleans, strings. State a type explicitly
  when it matters (`radius (float)`) -- otherwise it's inferred the way a
  typical statically typed language would (a whole number → integer, a
  decimal → float, quoted text → string).
- **Arithmetic and comparison:** `+ - * / %`, `= != < <= > >=`, `and`/`or`,
  and negation/inversion (`-x`, "the opposite of `flag`").
- **Control flow:** `if`/`else`, loops ("for each number from 1 to 15",
  "while X, do Y") -- describe it however reads naturally; naturalc
  translates it into the language's actual primitive (labels and jumps)
  itself.
- **Functions:** multiple functions, calling each other, parameters,
  return values.
- **Arrays:** fixed-size lists of a single element type ("store the numbers
  10, 20, 30 in a list").
- **Sum types / tagged unions / records** (see `examples/shapes.md`,
  `examples/structs.md`): "a kind of thing that's either A or B," or a
  single fixed shape ("a Point has an x and y coordinate").
- **Recursive data structures** (see `examples/linked_list.md`): "a list is
  either empty, or a number followed by the rest of the list" -- the only
  way to describe something self-referential; there's no general pointer
  type otherwise.
- **Command-line arguments to the compiled program** (see
  `examples/cli_args.md`, `examples/calculator.md`): describe `main`'s
  parameters as "arguments (command line argument)" and they'll be read
  from the compiled binary's own `argv`.
- **Multi-file programs** (see `examples/multi/`): each input file is one
  module; describe which functions call across files and naturalc resolves
  the linkage deterministically.
- **Printing** and **exiting the process with a specific code**
  ("print an error and exit with code 1").

### What it can't express

No generics, no closures/first-class functions, no garbage collection (heap
memory is freed only where the program says to free it), no growable
collections (arrays are fixed-size), and no mutating an array element or a
record field in place — describe building a new value instead of changing
one. These are deliberate boundaries, not bugs — see `SPEC.md`'s "Out of
Scope" section.

## Guidelines for reliable output

1. **Say "on its own line" or "followed by a newline" when you want one.**
   Printing never adds a newline on its own — if you want output on
   separate lines, say so explicitly (`fizzbuzz.txt` above does this for
   every branch).
2. **Being vague is fine; being self-contradictory is not.** "Add two
   numbers and print the result" (no specific numbers given) gets a
   reasonable default and a warning explaining the assumption made — that's
   fine. But if your own description conflicts with itself (the same case
   mapped to two different, incompatible actions), that's flagged as an
   error rather than silently guessed around. If a compile fails with an
   error about your input being contradictory, look for a place where you
   said two different things about the same thing.
3. **State types on function parameters and record/ADT fields**,
   especially in structured pseudocode — `radius (float)`, not just
   `radius`. It's inferred if omitted, but being explicit avoids the model
   guessing wrong between, say, an integer and a float.
4. **Describe sum types as "a kind of thing that's either A or B."** This
   phrasing (or an equivalent "variants" list, see `shapes.md`) is what
   reliably produces a tagged union instead of the model inventing separate
   unrelated functions for each case.
5. **Describe recursive structures explicitly as self-referential** ("a
   list is either empty, or a value followed by the rest of the list") —
   this is the one place naturalc needs the recursion spelled out, since
   there's no implicit pointer/reference concept otherwise.
6. **Keep one input file to one module's worth of behavior.** For a
   multi-file program, split by module the same way you'd split source
   files in any other language, and describe cross-file calls explicitly
   (see `examples/multi/`).
7. **If something doesn't compile, check `--emit=hir` first.** `naturalc
   <input> --emit=hir` prints the exact typed IR the model produced,
   without lowering or linking — the fastest way to see whether the model
   misunderstood the input or whether it's a genuine input ambiguity.

## Example gallery

`examples/` has real, working input files:

| File | Demonstrates |
|------|---------------|
| `main.txt`, `fibonacci.txt`, `fizzbuzz.txt` | Basic arithmetic, control flow, recursion |
| `strings.md`, `string_compare.txt` | String building and comparison |
| `arrays.md` | Fixed-size arrays |
| `structs.md`, `shapes.md` | Records and sum types (ADTs) |
| `linked_list.md` | Self-referential data (recursive ADTs) |
| `calculator.md`, `cli_args.md` | Command-line arguments to the compiled program |
| `exit_codes.md` | Explicit process exit codes |
| `temperature.md`, `rectangle.md` | Small self-contained programs, good starting templates |
| `multi/` | A program split across multiple input files/modules |

Compile any of them the same way:

```sh
cargo run -- examples/fizzbuzz.txt lib/std/*.nir -o fizzbuzz && ./fizzbuzz
```

`lib/std/*.nir` is the standard library. Printing, number-to-text
conversion, and `exit` come from it, so leave it out only for a program that
uses none of them.
