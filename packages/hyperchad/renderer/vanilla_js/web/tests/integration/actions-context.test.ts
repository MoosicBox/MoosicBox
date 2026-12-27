import { describe, expect, test, vi } from 'vitest';
import { evaluate } from '../../src/actions';

const run = <T>(script: string, element = document.createElement('div')) =>
    evaluate<T>(script, { element });

describe('the context of an action', () => {
    test('has ranges', () => {
        expect(run('ctx.range(1,4,false)')).toEqual([1, 2, 3]);
        expect(run('ctx.range(1,4,true)')).toEqual([1, 2, 3, 4]);
        expect(run('ctx.range(4,1,true)')).toEqual([]);
    });

    test('undoes only the branches that were taken', () => {
        const script = (x: boolean) =>
            `if(${x}){ctx.ar('a();');}else{ctx.ar('b();');}ctx.gr('c();')`;
        expect(run(script(true))).toBe('c();a();');
        expect(run(script(false))).toBe('c();b();');
        expect(run("if(false){ctx.ar('a();');}ctx.gr('')")).toBe('');
    });

    test('throttles each script of an element by itself, with an ID or not', () => {
        const script = (ms: number) =>
            `let a=0,b=0;ctx.throttle(()=>{a++;},${ms});ctx.throttle(()=>{b++;},${ms});[a,b]`;

        const element = document.createElement('div');
        expect(run(script(1000), element)).toEqual([1, 1]);
        expect(run(script(1000), element)).toEqual([0, 0]);
        expect(run(script(1000))).toEqual([1, 1]);

        // A render may replace an element with an ID
        const withId = () => {
            const element = document.createElement('div');
            element.id = 'throttled';
            return element;
        };
        expect(run(script(1000), withId())).toEqual([1, 1]);
        expect(run(script(1000), withId())).toEqual([0, 0]);
        expect(run(script(0), withId())).toEqual([1, 1]);
        expect(run(script(0), withId())).toEqual([1, 1]);
    });

    test('forgets a throttled script once its time is over', () => {
        const now = vi.spyOn(Date, 'now');
        const forget = vi.spyOn(Map.prototype, 'delete');
        const element = document.createElement('div');
        const seek = (to: number) =>
            run(`let to=0;ctx.throttle(()=>{to=${to};},100);to`, element);
        try {
            now.mockReturnValue(1000);
            expect(seek(1)).toBe(1);
            now.mockReturnValue(1050);
            expect(seek(2)).toBe(2);
            expect(seek(1)).toBe(0);
            expect(forget).not.toHaveBeenCalled();
            now.mockReturnValue(1100);
            expect(seek(3)).toBe(3);
            expect(forget.mock.calls).toEqual([['()=>{to=1;}']]);
            expect(seek(2)).toBe(0);
        } finally {
            now.mockRestore();
            forget.mockRestore();
        }
    });

    test('is not hidden by a variable of the script', () => {
        for (const name of ['g', 'a', 'c', 'run', 'script', 'evaluate']) {
            for (const declare of ['var', 'let', 'const']) {
                const script = `${declare} ${name}=2;ctx.range(0,${name},false)`;
                expect(run(script), script).toEqual([0, 1]);
            }
        }
    });
});
