import type { TestProject } from "vitest/node";

import { startRealtime } from "./helpers/realtime";
import type { SigningKey } from "./helpers/token";

declare module "vitest" {
  export interface ProvidedContext {
    realtime: { url: string; signingKey: SigningKey };
  }
}

export default async function setup(project: TestProject): Promise<() => Promise<void>> {
  const realtime = await startRealtime();

  project.provide("realtime", { url: realtime.url, signingKey: realtime.signingKey });

  return () => realtime.stop();
}
