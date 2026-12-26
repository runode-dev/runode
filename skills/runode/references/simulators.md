# iOS, Android and HarmonyOS simulators

`runode simulator` operates the simulators on the computer your terminal runs
on. iOS needs a Mac with Xcode, Android the SDK with its emulator, HarmonyOS
DevEco Studio or its command line tools.

## Pick a device

```sh
runode simulator list          # NAME, PLATFORM, SYSTEM, STATE, ID
runode simulator list --json
```

Name a device by its id, its name, or a part that only one has. `show`, `boot`
and `shutdown` take it as their argument, every other command as
`--device DEVICE`. While exactly one is running you can leave it out; give it
anyway when the user has devices of their own running, so that yours is the one
you operate. One whose STATE is `unreachable` (`"out_of_reach": true` in the
JSON, next to `"state": "booted"`) runs too, but runode cannot operate it:
another program opened it in a place of its own, or it is a watch or a TV.

```sh
runode simulator boot Pixel_9            # can take minutes the first time
runode simulator show Pixel_9            # put its screen in the app's window
runode simulator shutdown Pixel_9
```

They run without a window. Use `show` when the user wants to watch. A
simulator that was already running belongs to the user or to another agent: do
not shut it down or install over its apps without asking, and shut down the ones
you booted when you are done.

## Create one of your own

When the user's devices are in use, or none fits, create your own and delete it
when you are done:

```sh
runode simulator systems ios                       # what is downloaded
runode simulator models ios                        # what it can be
runode simulator create ios 'My test' --model 'iPhone 17'   # prints its id
runode simulator boot 'My test'
runode simulator shutdown 'My test'
runode simulator delete 'My test'                  # with its apps and data
```

Delete only what you created. The platforms are `ios`, `android` and `harmony`;
`--system` picks another downloaded system than the newest.

`runode simulator systems ios --all` also lists what can be downloaded, and
`runode simulator download ios 'iOS 26.4'` gets it. That is several GB and can
take long, so ask the user first. Android and HarmonyOS systems come with a
licence: if it is not accepted yet, `download` prints it and fails outside a
terminal. Ask the user to run the command themselves; do not accept it for them.

## Start a HarmonyOS emulator

A HarmonyOS emulator does not start until the user has accepted Huawei's
licences. Do not accept them yourself: ask the user to run
`Emulator -license`. When its system image changed, it asks in a dialog of its
own whether to wipe its data, and `boot` waits meanwhile: if booting takes more
than two minutes, ask the user to look for that dialog. `show` works only for
one that Runode booted.

## Look, act, look again

```sh
runode simulator install app/build/outputs/apk/debug/app-debug.apk
runode simulator launch com.example.myapp
runode simulator elements
```

`elements` prints the app or system dialog in front as a tree, one element per
line:

```
Application "Files" 1311,603 2622x1206
  Button "Back" #DOC.navBarButton.backInHistory 180,138 108x108 disabled
  TextField ="Search" 1311,300 2154x132 focused
  Group "Tab Bar" #DOC.browsingModeTabBar 1311,1110 2622x192
    RadioButton "Recents" ="1" 1074,1080 282x108
```

That is the kind, the label in quotes, `=` and the value, `#` and the id, the
X,Y of its middle, its WIDTHxHEIGHT, then `disabled` or `focused`. Pass the X,Y
to `tap` as they are. `--json` has the top left corner (`x`, `y`) instead of the
middle, and the `depth` in the tree.

- Coordinates are pixels of the screenshot, from its top left corner, turned the
  way the screen is turned. They change when it rotates.
- An element whose X,Y is outside the screen is scrolled away: swipe, then read
  the elements again.
- Read them again after every action that changes the screen. An app may still
  be moving right after a tap; if what you expect is not there, look once more
  before you act on it.
- On Android it takes about 2 seconds, and fails while something on the screen
  keeps moving (a video, a spinner). Take a screenshot instead.
- On HarmonyOS the windows come one after another, the front one first, the
  status bar too.
- What an app draws itself (a game, a map, a canvas) has no elements. Use a
  screenshot for that, and to judge how something looks.

## Operate it

```sh
runode simulator tap 603 2225
runode simulator swipe 603 2000 603 600                  # scroll down
runode simulator swipe 603 1200 603 1200 --duration 800  # a long press
runode simulator type 'hello@example.com'  # into the field that has the focus
runode simulator press home
runode simulator screenshot /tmp/screen.png
```

- `type` needs a focused field: tap it first.
- `press` takes `home`, `back` (not on iOS), `app-switcher`, `power`,
  `volume-up`, `volume-down` and `rotate` (a quarter turn counterclockwise).
  Only apps that support it turn with the phone.
- On an iOS simulator, text other than plain ASCII goes through its clipboard,
  and iOS may ask on its screen whether to allow the paste: read the elements
  and answer.
- On a new HarmonyOS emulator, the keyboard covers the screen with its terms
  when a field gets the focus, and nothing can be typed until they are accepted.
  That is the user's decision: ask them to do it in the window `show` opens.

Everything else (logs, permissions, opening a URL, clearing an app's data) is
for `xcrun simctl`, which takes the id that `runode simulator list` shows,
`adb -s emulator-NNNN`, and `hdc -t 127.0.0.1:NNNNN`. The id of an Android
emulator is the name of its AVD, which `adb -s emulator-NNNN emu avd name`
prints; that of a HarmonyOS one is the name of its instance, which
`hdc -t 127.0.0.1:NNNNN shell param get ohos.qemu.hvd.name` prints.
