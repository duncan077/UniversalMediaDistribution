const WHEEL_GESTURE_GAP_MS = 180;

export function readerEdge() {
  let armed = false;
  let lastWheel = -Infinity;

  function turn(atBottom: boolean, startedAtEdge = armed): boolean {
    const advance = atBottom && startedAtEdge && armed;
    armed = atBottom;
    return advance;
  }

  return {
    observe(atBottom: boolean) { armed = atBottom; },
    atArmedEdge() { return armed; },
    turn,
    wheel(time: number, atBottom: () => boolean, advance: () => boolean) {
      // Only the first event can turn the page. Let the rest scroll natively.
      const newGesture = time - lastWheel > WHEEL_GESTURE_GAP_MS;
      lastWheel = time;
      return newGesture && turn(atBottom()) && advance();
    },
  };
}
