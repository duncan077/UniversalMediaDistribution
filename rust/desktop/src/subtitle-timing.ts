export function subtitleDelay(current: number | undefined, delta: number): number {
  return Math.min(300_000, Math.max(-300_000, (current ?? 0) + delta));
}

export function subtitleCueTiming() {
  const original = new WeakMap<TextTrackCue, {start:number;end:number}>();
  const checked = new WeakMap<TextTrack, {count:number;first:TextTrackCue;last:TextTrackCue;delay:number}>();
  return (track: TextTrack, delayMs: number) => {
    const cues = track.cues;
    if (!cues?.length) return;
    const previous = checked.get(track);
    if (!delayMs && !previous) return;
    const first = cues[0], last = cues[cues.length - 1];
    if (previous?.count === cues.length && previous.first === first && previous.last === last && previous.delay === delayMs) return;
    const delay = delayMs / 1000;
    for (const cue of Array.from(cues)) {
      const times = original.get(cue) ?? {start:cue.startTime,end:cue.endTime};
      original.set(cue, times);
      const start = Math.max(0, times.start + delay), end = Math.max(0, times.end + delay);
      if (cue.startTime !== start) cue.startTime = start;
      if (cue.endTime !== end) cue.endTime = end;
    }
    checked.set(track, {count:cues.length, first:cues[0], last:cues[cues.length - 1], delay:delayMs});
  };
}
