import { afterEach, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { setLocale } from "$lib/i18n/index.svelte";
import AdminPage from "./+page.svelte";

vi.mock("$lib/stores/auth.svelte", () => ({ getAuthStore: () => ({ isAdmin: true, loading: false }) }));
afterEach(() => vi.unstubAllGlobals());

function openSettings(initial: boolean) {
  setLocale("en");
  const fetch = vi.fn(async (url: string, options: RequestInit = {}) => {
    if (url === "/api/admin/settings" && !options.method) {
      return Response.json([{ key: "p2p_explicit_catalog", value: String(initial) }]);
    }
    if (url === "/api/admin/settings/p2p_explicit_catalog" && options.method === "PUT") {
      return Response.json({ key: "p2p_explicit_catalog", value: JSON.parse(String(options.body)).value });
    }
    if (url === "/api/admin/listing/status") return Response.json(null);
    return Response.json(null);
  });
  vi.stubGlobal("fetch", fetch);
  render(AdminPage);
  return { fetch, open: () => fireEvent.click(screen.getByRole("button", { name: "Settings" })) };
}

it.each([false, true])("persists the catalogue-sharing mode from %s", async initial => {
  const page = openSettings(initial);
  await page.open();
  const toggle = await screen.findByRole("switch", { name: "Catalogue sharing" });
  expect((toggle as HTMLInputElement).checked).toBe(initial);
  expect(screen.getByText(/Changing this setting requires a backend restart/)).toBeInTheDocument();

  await fireEvent.click(toggle);
  await waitFor(() => expect(page.fetch).toHaveBeenCalledWith(
    "/api/admin/settings/p2p_explicit_catalog",
    expect.objectContaining({ method: "PUT", body: JSON.stringify({ value: String(!initial) }) }),
  ));
  await waitFor(() => expect((toggle as HTMLInputElement).checked).toBe(!initial));
});
