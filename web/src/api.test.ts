import { expect, test } from "bun:test";

import { onGithub, placements, startupStatus, type Worker } from "./api.ts";

test("control reports event failures without any journal rows", () => {
  expect(startupStatus("events").label).toContain("event service");
  expect(startupStatus("events_failed").failure).toContain("/live");
  expect(startupStatus("lease_failed").failure).toContain("lease");
  expect(startupStatus("ready").label).toBe("");
  expect(startupStatus().failure).toBeUndefined();
});

test("automatic placement is only for containers, and native requires an online personal worker", () => {
  const personal: Worker = { id: "mac", name: "studio", mine: true, shared: false, online: true, native: true,
    temporary: false, draining: false, busy: 0, slots: 2 };
  const shared = { ...personal, id: "builder", mine: false, shared: true, container: true };
  const list = (workers: Worker[]) => placements({ cluster: null, workers, admin: false }).map(c => c.placement);
  expect(list([personal, shared])).toEqual([
    { execution: { runtime: "container" } },
    { environment: "mac", execution: { runtime: "native" } },
    { environment: "builder", execution: { runtime: "container" } },
  ]);
  expect(list([{ ...personal, online: false }, { ...shared, draining: true }])).toEqual([]);
});

test("github.com repositories are told from other URLs as control tells them", () => {
  for (const url of [
    "https://github.com/adamchol/my.repo",
    "https://github.com/adamchol/my.repo.git",
    "https://github.com/adamchol/my.repo/",
    " git@github.com:adamchol/my.repo.git",
    "ssh://git@github.com/adamchol/my.repo",
  ])
    expect(onGithub(url)).toBe(true);
  for (const url of ["https://gitlab.com/a/b", "https://github.com/adamchol", "https://github.com/a/b/tree/main", "https://github.com.evil.com/a/b", ""])
    expect(onGithub(url)).toBe(false);
});
