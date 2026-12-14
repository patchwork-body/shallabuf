import type { ClientMessage } from "./protocol";

export type OutboxOptions = {
  /** Flush after this many milliseconds without another message. */
  batchWaitMs?: number;
  /** Flush this many milliseconds after the first message, even if more keep arriving. */
  maxBatchWaitMs?: number;
  /** Maximum UTF-8 bytes per JSON array, including brackets and commas. */
  maxMessageBytes?: number;
};

export const MAX_BATCH_WAIT_MS = 50;
export const BATCH_WAIT_MS = MAX_BATCH_WAIT_MS / 5;
export const MAX_MESSAGE_BYTES = 64 * 1024;

/** Hands one batch to the connection, or returns `false` to refuse it. */
type Send = (batch: string) => boolean;

type ResolvedOutboxOptions = Required<OutboxOptions>;

const resolveOptions = (options: OutboxOptions): ResolvedOutboxOptions => {
  const resolved: ResolvedOutboxOptions = {
    batchWaitMs: options.batchWaitMs ?? BATCH_WAIT_MS,
    maxBatchWaitMs: options.maxBatchWaitMs ?? MAX_BATCH_WAIT_MS,
    maxMessageBytes: options.maxMessageBytes ?? MAX_MESSAGE_BYTES,
  };

  for (const [name, value] of Object.entries(resolved)) {
    if (!(Number.isFinite(value) && value > 0)) {
      throw new TypeError(`${name} must be a positive number, not ${value}`);
    }
  }

  if (resolved.batchWaitMs > resolved.maxBatchWaitMs) {
    throw new TypeError(
      `batchWaitMs (${resolved.batchWaitMs}) must not exceed maxBatchWaitMs (${resolved.maxBatchWaitMs})`,
    );
  }

  return resolved;
};

const encoder = new TextEncoder();

type Message = Exclude<ClientMessage, { type: "auth" }>;

const BRACKET_BYTES = 2;

class Batch {
  readonly #messages: string[] = [];
  #bytes = BRACKET_BYTES;

  get isEmpty(): boolean {
    return this.#messages.length === 0;
  }

  /** Whether a message of `bytes` keeps the batch within `limit`, counting the comma before it. */
  fits(bytes: number, limit: number): boolean {
    return this.#sizeWith(bytes) <= limit;
  }

  append(text: string, bytes: number): void {
    this.#bytes = this.#sizeWith(bytes);
    this.#messages.push(text);
  }

  serialize(): string {
    return `[${this.#messages.join(",")}]`;
  }

  #sizeWith(bytes: number): number {
    return this.#bytes + bytes + (this.isEmpty ? 0 : 1);
  }
}

export class Outbox {
  readonly #options: ResolvedOutboxOptions;

  // A Set iterates in insertion order, visits entries added during the loop and tolerates deletes:
  // a sender may push, pause or clear in the middle of a flush.
  readonly #heldBatches = new Set<Batch>();

  #currentBatch = new Batch();
  #draining = false;
  #send: Send | null = null;
  #debounceTimer: ReturnType<typeof setTimeout> | undefined;
  #deadlineTimer: ReturnType<typeof setTimeout> | undefined;

  constructor(options: OutboxOptions = {}) {
    this.#options = resolveOptions(options);
  }

  push({ type, ...fields }: Message): void {
    // `type` leads each command on the wire, whatever the caller's property order.
    const text = JSON.stringify({ type, ...fields });
    const bytes = encoder.encode(text).length;
    const limit = this.#options.maxMessageBytes;

    const full = !this.#currentBatch.fits(bytes, limit);
    if (full) {
      this.#seal();
    }

    // `this.#currentBatch` was emptied by `this.#seal`
    this.#currentBatch.append(text, bytes);

    if (full && this.#send !== null) {
      // Both timers were started for the batch sent here.
      // `#scheduleFlush` keeps a deadline that is already running,
      // so without this the fresh batch would be flushed on the old one.
      this.#stopTimers();
      this.#drain();
    }

    // Nothing is timed while paused,
    // whether by the caller or by a sender that refused the sealed batch.
    if (this.#send !== null) {
      this.#scheduleFlush();
    }
  }

  /**
   * Sends everything held, then each batch as it fills or its wait runs out.
   */
  resume(send: Send): void {
    this.#send = send;
    this.#flush();
  }

  pause(): void {
    this.#send = null;
    this.#stopTimers();
  }

  clear(): void {
    this.#stopTimers();
    this.#heldBatches.clear();
    this.#currentBatch = new Batch();
  }

  /** Sends everything pushed so far. */
  #flush(): void {
    this.#stopTimers();
    this.#seal();
    this.#drain();
  }

  /** Sends `#heldBatches` in FIFO order until none is left or the outbox pauses. */
  #drain(): void {
    // A sender can enqueue more batches. The outer loop will reach them in order.
    if (this.#draining) {
      return;
    }

    this.#draining = true;
    try {
      for (const batch of this.#heldBatches) {
        if (this.#send === null) {
          break;
        }

        const sent = this.#send(batch.serialize());

        if (!sent) {
          this.pause();
          break;
        }

        this.#heldBatches.delete(batch);
      }
    } catch (error) {
      // A sender refuses a batch by returning `false`; a throw is a bug in the sender.
      // The batch stays held, and pausing keeps later flushes from hitting the same error.
      this.pause();
      throw error;
    } finally {
      this.#draining = false;
    }
  }

  #scheduleFlush(): void {
    clearTimeout(this.#debounceTimer);
    this.#debounceTimer = setTimeout(() => this.#flush(), this.#options.batchWaitMs);
    this.#deadlineTimer ??= setTimeout(() => this.#flush(), this.#options.maxBatchWaitMs);
  }

  #seal(): void {
    if (!this.#currentBatch.isEmpty) {
      this.#heldBatches.add(this.#currentBatch);
      this.#currentBatch = new Batch();
    }
  }

  #stopTimers(): void {
    clearTimeout(this.#debounceTimer);
    clearTimeout(this.#deadlineTimer);
    this.#debounceTimer = undefined;
    this.#deadlineTimer = undefined;
  }
}
