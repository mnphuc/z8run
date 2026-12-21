import { AuthFormLayout } from "@/components/ui/AuthFormLayout";
import { useLocale } from "@/i18n";
import { formInputClass, formLabelClass } from "@/lib/styles";
import { useAuthStore } from "@/stores/authStore";
import { UserPlus } from "lucide-react";
import { useEffect, useState } from "react";
import { useNavigate } from "react-router-dom";
import { authCopy } from "./authCopy";

export function RegisterPage() {
  const locale = useLocale();
  const t = authCopy[locale];
  const { register, loading, error, user, clearError } = useAuthStore();
  const navigate = useNavigate();
  const [email, setEmail] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");

  useEffect(() => {
    if (user) navigate("/");
  }, [user, navigate]);

  useEffect(() => {
    clearError();
  }, [clearError]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await register(email, username, password);
  };

  return (
    <AuthFormLayout
      title={t.createAccount}
      subtitle={t.engine}
      error={error ? (locale === "vi" ? t.registerError : error) : null}
      submitLabel={t.createAccount}
      submitLoadingLabel={t.creatingAccount}
      submitIcon={UserPlus}
      loading={loading}
      onSubmit={handleSubmit}
      footerText={t.hasAccount}
      footerLinkText={t.signIn}
      footerLinkTo="/login"
    >
      <div>
        <label htmlFor="register-email" className={formLabelClass}>
          {t.email}
        </label>
        <input
          id="register-email"
          type="email"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
          className={formInputClass}
          placeholder={t.emailExample}
          autoComplete="email"
          required
        />
      </div>
      <div>
        <label htmlFor="register-username" className={formLabelClass}>
          {t.username}
        </label>
        <input
          id="register-username"
          type="text"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          className={formInputClass}
          placeholder={t.usernameExample}
          autoComplete="username"
          required
        />
      </div>
      <div>
        <label htmlFor="register-password" className={formLabelClass}>
          {t.password}
        </label>
        <input
          id="register-password"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          className={formInputClass}
          placeholder="••••••••"
          autoComplete="new-password"
          required
        />
      </div>
    </AuthFormLayout>
  );
}
