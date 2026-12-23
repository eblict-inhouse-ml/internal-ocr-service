"use client";

import { useParams } from "next/navigation";

import { JobDetail } from "@/components/JobDetail";

export default function JobPage() {
  const { id } = useParams<{ id: string }>();
  return <JobDetail id={id} />;
}
