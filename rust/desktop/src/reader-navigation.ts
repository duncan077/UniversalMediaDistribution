const WHEEL_GESTURE_GAP_MS = 180;

export function readerEdge() {
  let armed = false;
  let lastWheel = -Infinity;
  let wheelConsumed = false;

  function turn(atBottom: boolean, startedAtEdge = armed): boolean {
    const advance = atBottom && startedAtEdge && armed;
    armed = atBottom;
    return advance;
  }

  return {
    observe(atBottom: boolean) { armed = atBottom; },
    atArmedEdge() { return armed; },
    turn,
    wheel(time: number, atBottom: boolean, advance: () => boolean) {
      // Only the first event can turn the page. The rest may be touchpad momentum.
      if (time - lastWheel > WHEEL_GESTURE_GAP_MS) {
        wheelConsumed = turn(atBottom) && advance();
      }
      lastWheel = time;
      return wheelConsumed;
    },
  };
}
