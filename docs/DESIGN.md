# Design

The user is stressed and may be about to lose something. The interface should feel calm,
certain and slow to do harm.

## Principles

1. **One path.** Six steps down the left: choose, protect, scan, select, recover, fix. Each
   page has one primary button. Optional steps say so.
2. **Say what happened, then what to do.** "The drive was disconnected. Plug it back in and
   resume." Error codes go in the log or a details section.
3. **Honest states.** Colour carries meaning and always comes with words: green is proven,
   amber needs checking, red is lost or destructive. Never colour alone.
4. **Danger takes effort.** Erasing sits last, unlocks only after recovery, has a red button
   and makes the user type a word. Nothing destructive is ever a default.
5. **Show progress in the user's terms.** Files found, size copied, time left.

## Visual language

Defined once, in `crates/salvage-gui/src/theme.rs`. Use `Palette`, never a literal colour.

- One blue accent for the primary action and the current step; neutral greys otherwise.
- Light and dark follow the system. Check both when changing a screen.
- 15 pt body text. Cards group one topic each. No decoration that carries no information.

## Words

Plain English, short sentences, no jargon: "drive" not "block device", "safety copy" not
"image" (except for "disk image" files), "deep scan" not "carving". No exclamation marks and
no jokes: the user has just lost their files.

## Accessibility

Everything works from the keyboard and has an accessible name. Hand-painted controls need
`widget_info`. The installer test drives the app through those names, so a missing one
fails the build.
