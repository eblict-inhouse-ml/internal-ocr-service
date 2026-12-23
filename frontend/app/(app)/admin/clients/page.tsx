import { AdminGuard } from "@/components/AdminGuard";
import { ClientsAdmin } from "@/components/ClientsAdmin";

export default function Page() {
  return (
    <AdminGuard>
      <ClientsAdmin />
    </AdminGuard>
  );
}
