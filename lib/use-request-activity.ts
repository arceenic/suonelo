import { useEffect, useRef, useState } from "react";
import { observeActivity } from "./application-activity";

/** Keep cached results while invalidating work from hidden views or old accounts. */
export function useRequestActivity(epoch: number, park: () => void, enabled = true) {
  const state = useRef({ active: false, generation: 0, epoch, enabled });
  const parkRef = useRef(park);
  const [activation, setActivation] = useState(0);
  parkRef.current = park;
  if (state.current.epoch !== epoch || state.current.enabled !== enabled) {
    state.current.epoch = epoch;
    state.current.enabled = enabled;
    state.current.generation += 1;
  }
  useEffect(() => {
    const stop = observeActivity(activity => {
      state.current.active = activity.active;
      state.current.generation += 1;
      if (activity.active) setActivation(value => value + 1);
      else parkRef.current();
    });
    return () => { state.current.active = false; state.current.generation += 1; stop(); };
  }, []);
  const capture = () => {
    const ticket = state.current.generation;
    return () => state.current.active && state.current.enabled && ticket === state.current.generation;
  };
  return { activation, state, capture };
}
