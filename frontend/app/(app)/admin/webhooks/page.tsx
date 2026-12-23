import { AdminGuard } from "@/components/AdminGuard";
import { WebhooksAdmin } from "@/components/WebhooksAdmin";

export default function Page() {
  return (
    <AdminGuard>
      <WebhooksAdmin />
    </AdminGuard>
  );
}
