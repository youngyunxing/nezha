export const TEXTURE_ATLAS_FAILURE_WINDOW_MS = 30_000;
export const TEXTURE_ATLAS_FAILURE_LIMIT = 3;

export function recordTextureAtlasChange(
  previous: number[],
  now: number,
): { times: number[]; shouldFallback: boolean } {
  const times = [
    ...previous.filter((time) => now - time >= 0 && now - time <= TEXTURE_ATLAS_FAILURE_WINDOW_MS),
    now,
  ];
  return { times, shouldFallback: times.length >= TEXTURE_ATLAS_FAILURE_LIMIT };
}
