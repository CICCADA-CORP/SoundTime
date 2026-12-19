import { afterEach, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { setLocale } from "$lib/i18n/index.svelte";
import AdminPage from "./+page.svelte";

vi.mock("$lib/stores/auth.svelte", () => ({ getAuthStore: () => ({ isAdmin: true, loading: false }) }));
afterEach(() => vi.unstubAllGlobals());

function openPeers(withRequest: boolean) {
  setLocale("en");
  let requests = withRequest
    ? [{ node_id: "requester", name: "Requesting peer", requested_at: "2026-12-19T10:00:00Z", is_online: true }]
    : [];
  const fetch = vi.fn(async (url: string, options: RequestInit = {}) => {
    if (url === "/api/p2p/status") return Response.json({
      enabled: true, explicit_catalog: true, node_id: "local-node", direct_addresses: 1,
      peer_count: 3, online_peer_count: 2,
    });
    if (url === "/api/admin/p2p/peers") return Response.json([
      { node_id: "automatic", name: "Automatic", explicit_catalog: false, catalog_followed: false,
        is_online: true, track_count: 2 },
      { node_id: "guarded", name: "Guarded", explicit_catalog: true, catalog_followed: false,
        is_online: true, track_count: 3 },
      { node_id: "legacy", name: "Legacy", explicit_catalog: null, catalog_followed: null,
        is_online: false, track_count: 1 },
    ]);
    if (url === "/api/admin/p2p/peer-requests") return Response.json(requests);
    if (url === "/api/admin/p2p/peer-requests/requester/approve" || url === "/api/admin/p2p/peer-requests/requester/reject") {
      requests = [];
      return Response.json({ message: "Decision saved" });
    }
    return Response.json(null);
  });
  vi.stubGlobal("fetch", fetch);
  render(AdminPage);
  return { fetch, open: () => fireEvent.click(screen.getByRole("button", { name: "P2P Status" })) };
}

it("shows remote catalogue modes, the local Node ID hint and the empty request state", async () => {
  const page = openPeers(false);
  await page.open();
  expect(await screen.findByText("Automatic catalogue")).toBeInTheDocument();
  expect(screen.getByText("Approval required")).toBeInTheDocument();
  expect(screen.getByText("Unknown mode · older version")).toBeInTheDocument();
  expect(screen.getByText("Ask them to add your Node ID: local-node")).toBeInTheDocument();
  expect(screen.getByText("Catalogue access requests")).toBeInTheDocument();
  expect(screen.getByText("No requests.")).toBeInTheDocument();
});

it.each(["approve", "reject"] as const)("records a catalogue request decision: %s", async decision => {
  const page = openPeers(true);
  await page.open();
  const label = decision === "approve" ? "Approve · Requesting peer" : "Reject · Requesting peer";
  await fireEvent.click(await screen.findByRole("button", { name: label }));
  expect(await screen.findByText("No requests.")).toBeInTheDocument();
  await waitFor(() => expect(page.fetch).toHaveBeenCalledWith(
    `/api/admin/p2p/peer-requests/requester/${decision}`,
    expect.objectContaining({ method: "POST" }),
  ));
  expect(screen.queryByRole("button", { name: label })).toBeNull();
});
