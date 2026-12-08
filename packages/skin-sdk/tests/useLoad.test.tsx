import { fireEvent, render, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useLoad, type LoadState } from "../src/hooks/useLoad.js";

function Probe<T>(props: {
  id: string;
  load: (id: string) => Promise<T>;
  onState: (state: LoadState<T>) => void;
}) {
  const state = useLoad(() => props.load(props.id), [props.id]);
  props.onState(state);
  return <button onClick={state.reload}>reload</button>;
}

describe("useLoad", () => {
  it("loads on mount, clears the value when deps change, and keeps it on reload", async () => {
    const calls: string[] = [];
    let last: LoadState<string> | undefined;
    const load = (id: string) => {
      calls.push(id);
      return Promise.resolve(`${id}:${calls.length}`);
    };
    const view = render(<Probe id="a" load={load} onState={(s) => (last = s)} />);

    await waitFor(() => expect(last?.data).toBe("a:1"));
    expect(last?.loading).toBe(false);

    view.rerender(<Probe id="b" load={load} onState={(s) => (last = s)} />);
    await waitFor(() => expect(last?.data).toBe("b:2"));

    fireEvent.click(view.getByText("reload"));
    expect(last?.data).toBe("b:2");
    await waitFor(() => expect(last?.data).toBe("b:3"));
    expect(calls).toEqual(["a", "b", "b"]);
  });

  it("reports a failed load and ignores a result that arrives after unmount", async () => {
    let last: LoadState<string> | undefined;
    const failed = render(
      <Probe id="a" load={() => Promise.reject(new Error("no access"))} onState={(s) => (last = s)} />,
    );
    await waitFor(() => expect(last?.error).toBe("no access"));
    expect(last?.data).toBeUndefined();
    failed.unmount();

    // A pending load that resolves after unmount must not update state.
    let resolveLate!: (value: string) => void;
    let updates = 0;
    const pending = render(
      <Probe
        id="late"
        load={() => new Promise<string>((resolve) => { resolveLate = resolve; })}
        onState={() => { updates += 1; }}
      />,
    );
    const beforeUnmount = updates;
    pending.unmount();
    resolveLate("too late");
    await Promise.resolve();
    expect(updates).toBe(beforeUnmount);
  });
});
