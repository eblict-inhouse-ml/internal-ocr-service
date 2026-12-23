import { AdminGuard } from "@/components/AdminGuard";
import { AuditAdmin } from "@/components/AuditAdmin";

export default function Page() {
  return (
    <AdminGuard>
      <AuditAdmin />
    </AdminGuard>
  );
}
