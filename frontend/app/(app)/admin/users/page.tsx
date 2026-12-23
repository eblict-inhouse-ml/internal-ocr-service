import { AdminGuard } from "@/components/AdminGuard";
import { UsersAdmin } from "@/components/UsersAdmin";

export default function Page() {
  return (
    <AdminGuard>
      <UsersAdmin />
    </AdminGuard>
  );
}
