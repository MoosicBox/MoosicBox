import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest';
import { Backoff, isFinalStatus } from '../../src/backoff';

describe('Backoff', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    test('pauses grow up to the limit, and a success resets them', () => {
        const backoff = new Backoff();
        const pauses = Array.from({ length: 7 }, () => backoff.wait(() => {}));

        expect(pauses).toEqual([
            1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000,
        ]);

        backoff.reset();
        expect(backoff.wait(() => {})).toBe(1_000);
        backoff.cancel();
    });

    test('retries once after the pause', () => {
        const backoff = new Backoff();
        const retry = vi.fn();
        backoff.wait(retry);

        vi.advanceTimersByTime(999);
        expect(retry).not.toHaveBeenCalled();
        vi.advanceTimersByTime(60_000);
        expect(retry).toHaveBeenCalledTimes(1);
    });

    test.each([
        ['online', () => window.dispatchEvent(new Event('online'))],
        [
            'visible',
            () => document.dispatchEvent(new Event('visibilitychange')),
        ],
    ])('retries at once when the browser is %s again', (_, wake) => {
        const backoff = new Backoff();
        for (let i = 0; i < 6; i++) backoff.wait(() => {});
        const retry = vi.fn();
        backoff.wait(retry);

        wake();
        expect(retry).toHaveBeenCalledTimes(1);

        vi.advanceTimersByTime(60_000);
        expect(retry).toHaveBeenCalledTimes(1);
        expect(backoff.wait(() => {})).toBe(1_000);
        backoff.cancel();
    });

    test('a request that was under way when the browser came back starts over', () => {
        const backoff = new Backoff();
        for (let i = 0; i < 6; i++) backoff.wait(() => {});
        vi.advanceTimersByTime(30_000);

        window.dispatchEvent(new Event('online'));

        expect(backoff.wait(() => {})).toBe(1_000);
        backoff.cancel();
    });

    test('a server can change the first pause, but not to none', () => {
        const backoff = new Backoff();
        backoff.setFirst(3_000);
        expect(backoff.wait(() => {})).toBe(3_000);
        backoff.reset();

        backoff.setFirst(0);
        expect(backoff.wait(() => {})).toBe(500);
        expect(backoff.wait(() => {})).toBe(1_000);
        backoff.cancel();
    });

    test('a cancelled retry never comes', () => {
        const backoff = new Backoff();
        const retry = vi.fn();
        backoff.wait(retry);
        backoff.cancel();

        window.dispatchEvent(new Event('online'));
        vi.advanceTimersByTime(60_000);
        expect(retry).not.toHaveBeenCalled();
    });

    test('only refusals are final', () => {
        expect([400, 401, 403, 404, 410].every(isFinalStatus)).toBe(true);
        expect([200, 408, 425, 429, 500, 502, 503].some(isFinalStatus)).toBe(
            false,
        );
    });
});
