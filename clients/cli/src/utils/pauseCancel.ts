/** Confirm a wait-cancel before the CLI reports the run paused. */

export class UnconfirmedPauseError extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`Server pause is unconfirmed (HTTP ${status}). Leftover work may still be running.`);
    this.name = "UnconfirmedPauseError";
    this.status = status;
  }
}

export type PauseCancelClient = {
  runs: {
    fetch<T>(
      path: string,
      options: {
        method: "POST";
        params: { wait: "1"; action: "interrupt" };
        signal: AbortSignal;
        withResponse: true;
      },
    ): Promise<[T, Response]>;
  };
};

export async function requestConfirmedPause(
  client: PauseCancelClient,
  threadId: string,
  runId: string,
  signal: AbortSignal,
): Promise<void> {
  const [, response] = await client.runs.fetch(
    `/threads/${threadId}/runs/${runId}/cancel`,
    {
      method: "POST",
      params: { wait: "1", action: "interrupt" },
      signal,
      withResponse: true,
    },
  );
  if (response.status !== 200 && response.status !== 204) {
    throw new UnconfirmedPauseError(response.status);
  }
}
