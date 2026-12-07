"use client";

import { AppShell } from "@/components/app-shell";
import { useApp } from "@/lib/use-app";

export default function App() {
  const app = useApp();
  return <AppShell app={app} />;
}
