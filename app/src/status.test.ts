import { describe, expect, it } from "vitest";
import { makeStatus } from "./testing/fakeEngine";
import { BUSY_MS, IDLE_MS, formatCount, formatSeconds, isBusy, pollDelay, statusText } from "./status";

const left = (text: number, seconds?: number, photos = 0, photoSeconds?: number) =>
  makeStatus({
    progress: {
      text: { done: 0, left: text, seconds_left: seconds },
      photos: { done: 0, left: photos, seconds_left: photoSeconds },
    },
  });

describe("statusText", () => {
  it("says how many files are left and about how long, in words", () => {
    expect(statusText(left(1240, 240))).toBe("Indexing: 1,240 files left, about 4 minutes");
  });

  it("says nothing about time when there is no estimate yet", () => {
    expect(statusText(left(1240))).toBe("Indexing: 1,240 files left");
  });

  it("uses the singular for one file", () => {
    expect(statusText(left(1, 20))).toBe("Indexing: 1 file left, less than a minute");
  });

  it("says looking through folders while scanning", () => {
    expect(statusText(makeStatus({ scanning: true }))).toBe("Looking through folders…");
  });

  it("says paused, and paused on battery when that setting holds the work", () => {
    expect(statusText(makeStatus({ paused: true }))).toBe("Paused");
    const onBattery = left(50);
    onBattery.on_battery = true;
    expect(statusText(onBattery, { contents: true, photos: true, battery: "pause", excluded: [] })).toBe(
      "Paused on battery",
    );
    expect(statusText(onBattery, { contents: true, photos: true, battery: "slow", excluded: [] })).toBe(
      "Indexing: 50 files left",
    );
  });

  it("says photos need their model when it is missing and photos are on", () => {
    const status = makeStatus({ photos: { indexed: 0, waiting: 4, model: "missing" } });
    expect(statusText(status, { contents: true, photos: true, battery: "slow", excluded: [] })).toBe(
      "Photos need their model",
    );
    expect(statusText(status, { contents: true, photos: false, battery: "slow", excluded: [] })).toBe("");
  });

  it("says how many files could not be read, quietly, when idle", () => {
    expect(statusText(makeStatus({ failed: 12 }))).toBe("12 files could not be read");
    expect(statusText(makeStatus({ failed: 1 }))).toBe("1 file could not be read");
  });

  it("is empty when idle", () => {
    expect(statusText(makeStatus())).toBe("");
  });

  it("uses the photo estimate while photos are left, which already includes the text time", () => {
    const status = left(100, 60, 20, 600);
    expect(statusText(status)).toBe("Indexing: 120 files left, about 10 minutes");
  });
});

describe("formatSeconds", () => {
  it("rounds honestly to minutes, then hours, in words", () => {
    expect(formatSeconds(0)).toBe("less than a minute");
    expect(formatSeconds(59)).toBe("less than a minute");
    expect(formatSeconds(60)).toBe("about 1 minute");
    expect(formatSeconds(89)).toBe("about 1 minute");
    expect(formatSeconds(90)).toBe("about 2 minutes");
    expect(formatSeconds(240)).toBe("about 4 minutes");
    expect(formatSeconds(3570)).toBe("about 1 hour");
    expect(formatSeconds(3600)).toBe("about 1 hour");
    expect(formatSeconds(7200)).toBe("about 2 hours");
  });
});

describe("formatCount", () => {
  it("groups thousands with commas", () => {
    expect(formatCount(7)).toBe("7");
    expect(formatCount(1240)).toBe("1,240");
    expect(formatCount(1234567)).toBe("1,234,567");
  });
});

describe("polling", () => {
  it("polls quickly only while something goes on", () => {
    expect(isBusy(left(3))).toBe(true);
    expect(isBusy(makeStatus({ scanning: true }))).toBe(true);
    expect(isBusy(makeStatus({ paused: true, scanning: true }))).toBe(false);
    expect(isBusy(makeStatus())).toBe(false);
    expect(pollDelay(true, left(3))).toBe(BUSY_MS);
    expect(pollDelay(true, makeStatus())).toBe(IDLE_MS);
    expect(BUSY_MS).toBe(2000);
    expect(IDLE_MS).toBe(10000);
  });

  it("has no poll at all while the window is hidden", () => {
    expect(pollDelay(false, left(3))).toBeNull();
    expect(pollDelay(false, null)).toBeNull();
  });
});
