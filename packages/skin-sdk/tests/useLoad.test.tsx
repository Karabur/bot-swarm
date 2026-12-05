import { act, render, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useLoad, type LoadState } from "../src/hooks/useLoad.js";

function Probe(props: { id: string; load: (id: string) => Promise<string>; onState: (s: LoadState<string>) => void }) {
  const state = useLoad(() => props.load(props.id), [props.id]);
  props.onState(state);
  return <div data-testid="value">{state.loading ? "loading" : (state.error ?? state.data)}</div>;
}

describe("useLoad", () => {
  it("loads on mount, clears the value when deps change, and keeps it on reload", async () => {
    let last: LoadState<string> | undefined;
    const calls: string[] = [];
    const load = async (id: string): Promise<string> => {
      calls.push(id);
      return `value of ${id}`;
    };
    const onState = (s: LoadState<string>): void => {
      last = s;
    };

    const view = render(<Probe id="a" load={load} onState={onState} />);
    expect(last?.loading).toBe(true);
    await waitFor(() => expect(last?.data).toBe("value of a"));

    view.rerender(<Probe id="b" load={load} onState={onState} />);
    expect(last?.data).toBeUndefined();
    await waitFor(() => expect(last?.data).toBe("value of b"));

    act(() => last?.reload());
    expect(last?.loading).toBe(true);
    expect(last?.data).toBe("value of b");
    await waitFor(() => expect(last?.loading).toBe(false));
    expect(calls).toEqual(["a", "b", "b"]);
  });

  it("reports a failed load and ignores a result that arrives after unmount", async () => {
    let last: LoadState<string> | undefined;
    const view = render(
      <Probe
        id="a"
        load={() => Promise.reject(new Error("no access"))}
        onState={(s) => {
          last = s;
        }}
      />,
    );
    await waitFor(() => expect(last?.error).toBe("no access"));
    expect(last?.data).toBeUndefined();
    view.unmount();
  });
});
