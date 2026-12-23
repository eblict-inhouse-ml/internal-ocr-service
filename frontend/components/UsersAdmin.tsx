"use client";

import { useState } from "react";

import { api } from "@/lib/api";
import { useT } from "@/lib/i18n";
import type { Role, UserRow } from "@/lib/types";
import { useApiData } from "@/lib/useApiData";

import { ErrorNote } from "./ErrorNote";

export function UsersAdmin() {
  const t = useT();
  const { data: users, error: loadError, reload } = useApiData<UserRow[]>("/api/web/admin/users");
  const [error, setError] = useState<unknown>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [form, setForm] = useState({ username: "", password: "", role: "user" as Role });
  const [resetting, setResetting] = useState<{ id: string; password: string } | null>(null);

  async function act(work: () => Promise<unknown>, done = true) {
    setError(null);
    setNotice(null);
    try {
      await work();
      if (done) setNotice(t("common.saved"));
      reload();
    } catch (err) {
      setError(err);
    }
  }

  return (
    <section className="space-y-6">
      <h1 className="text-xl font-semibold">{t("users.title")}</h1>
      <ErrorNote error={error ?? loadError} />
      {notice ? <p role="status" className="text-sm text-green-700">{notice}</p> : null}

      <form
        onSubmit={(e) => {
          e.preventDefault();
          void act(async () => {
            await api.post("/api/web/admin/users", form);
            setForm({ username: "", password: "", role: "user" });
          });
        }}
        className="grid gap-3 rounded border border-slate-200 bg-white p-4 sm:grid-cols-4"
      >
        <label className="text-sm">
          <span className="mb-1 block">{t("users.username")}</span>
          <input value={form.username} onChange={(e) => setForm({ ...form, username: e.target.value })} required className="w-full rounded border border-slate-300 px-2 py-1.5" />
        </label>
        <label className="text-sm">
          <span className="mb-1 block">{t("users.password")}</span>
          <input type="password" autoComplete="new-password" value={form.password} onChange={(e) => setForm({ ...form, password: e.target.value })} required className="w-full rounded border border-slate-300 px-2 py-1.5" />
        </label>
        <label className="text-sm">
          <span className="mb-1 block">{t("users.role")}</span>
          <select value={form.role} onChange={(e) => setForm({ ...form, role: e.target.value as Role })} className="w-full rounded border border-slate-300 px-2 py-1.5">
            <option value="user">{t("role.user")}</option>
            <option value="admin">{t("role.admin")}</option>
          </select>
        </label>
        <div className="flex items-end">
          <button type="submit" className="rounded bg-slate-900 px-3 py-2 text-sm font-medium text-white">
            {t("users.create")}
          </button>
        </div>
      </form>

      <div className="overflow-x-auto rounded border border-slate-200 bg-white">
        <table className="w-full text-left text-sm">
          <thead className="bg-slate-50 text-slate-600">
            <tr>
              <th className="px-3 py-2">{t("users.username")}</th>
              <th className="px-3 py-2">{t("users.role")}</th>
              <th className="px-3 py-2">{t("users.active")}</th>
              <th className="px-3 py-2" />
            </tr>
          </thead>
          <tbody>
            {(users ?? []).map((u) => (
              <tr key={u.id} className="border-t border-slate-100 align-top">
                <td className="px-3 py-2 font-medium">{u.username}</td>
                <td className="px-3 py-2">{t(`role.${u.role}`)}</td>
                <td className="px-3 py-2">{u.isActive ? t("common.yes") : t("common.no")}</td>
                <td className="space-y-2 px-3 py-2">
                  <div className="flex flex-wrap gap-2">
                    <button type="button" className="rounded border border-slate-300 px-2 py-1" onClick={() => void act(() => api.patch(`/api/web/admin/users/${u.id}`, { role: u.role === "admin" ? "user" : "admin" }))}>
                      {u.role === "admin" ? t("users.makeUser") : t("users.makeAdmin")}
                    </button>
                    <button type="button" className="rounded border border-slate-300 px-2 py-1" onClick={() => void act(() => api.patch(`/api/web/admin/users/${u.id}`, { isActive: !u.isActive }))}>
                      {u.isActive ? t("users.disable") : t("users.enable")}
                    </button>
                    <button type="button" className="rounded border border-slate-300 px-2 py-1" onClick={() => setResetting(resetting?.id === u.id ? null : { id: u.id, password: "" })}>
                      {t("users.reset")}
                    </button>
                  </div>
                  {resetting?.id === u.id ? (
                    <form
                      className="flex gap-2"
                      onSubmit={(e) => {
                        e.preventDefault();
                        void act(async () => {
                          await api.post(`/api/web/admin/users/${u.id}/password`, { password: resetting.password });
                          setResetting(null);
                        });
                      }}
                    >
                      <input type="password" autoComplete="new-password" aria-label={`${t("users.newPassword")} (${u.username})`} value={resetting.password} onChange={(e) => setResetting({ id: u.id, password: e.target.value })} required className="rounded border border-slate-300 px-2 py-1" />
                      <button type="submit" className="rounded bg-slate-900 px-2 py-1 text-white">
                        {t("common.save")}
                      </button>
                    </form>
                  ) : null}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}
