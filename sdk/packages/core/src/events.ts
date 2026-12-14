/**
 * Typed listeners over the platform's `EventTarget`.
 */
export class Events<Payloads extends Record<string, unknown>> {
  readonly #target = new EventTarget();

  /** Calls `listener` with every `event`'s payload; returns the function that stops it. */
  on<E extends keyof Payloads & string>(
    event: E,
    listener: (payload: Payloads[E]) => void,
  ): () => void {
    const stop = new AbortController();

    this.#target.addEventListener(
      event,
      (dispatched) => listener((dispatched as CustomEvent<Payloads[E]>).detail),
      { signal: stop.signal },
    );

    return () => stop.abort();
  }

  emit<E extends keyof Payloads & string>(event: E, payload: Payloads[E]): void {
    this.#target.dispatchEvent(new CustomEvent(event, { detail: payload }));
  }
}
