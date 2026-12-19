# @wordink/react

## 0.1.3

### Patch Changes

- Updated dependencies [8f3c6ca]
  - @wordink/core@0.1.2
  - @wordink/web@0.1.3

## 0.1.2

### Patch Changes

- 9f946e3: Prepare for npm publishing: ship the MIT LICENSE in every package and add the npm install line to the `@wordink/core` and `@wordink/local` READMEs.
- Updated dependencies [9f946e3]
  - @wordink/core@0.1.1
  - @wordink/web@0.1.2

## 0.1.1

### Patch Changes

- Updated dependencies [80deed5]
  - @wordink/web@0.1.1

## 0.1.0

### Minor Changes

- 10a10af: First release of `@wordink/react` (React 19). `useDictation({ provider, endpoint, onTranscript, … })` returns `{ state, level, interim, error, start, stop, press, release }`: the dictation is created on the first gesture, recreated when an option changes, destroyed on unmount (releasing the microphone), and callbacks can change on every render without restarting it. `<WordInkMic>` is a typed wrapper for `<wordink-mic>` that maps `onTranscript`, `onInterim`, `onError` and `onStart` to the element's `wordink-*` events, sets complex config as properties and forwards `ref` to the element. Both are safe to import during server rendering.

### Patch Changes

- Updated dependencies [10a10af]
- Updated dependencies [10a10af]
- Updated dependencies [10a10af]
- Updated dependencies [10a10af]
- Updated dependencies [10a10af]
- Updated dependencies [10a10af]
  - @wordink/core@0.1.0
  - @wordink/web@0.1.0
