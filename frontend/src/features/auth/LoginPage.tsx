import { AuthFormLayout } from "@/components/ui/AuthFormLayout";
import { useLocale } from "@/i18n";
import { formInputClass, formLabelClass } from "@/lib/styles";
import { useAuthStore } from "@/stores/authStore";
import { LogIn } from "lucide-react";
import { useEffect, useState } from "react";
import { useNavigate } from "react-router-dom";
import { authCopy } from "./authCopy";

export function LoginPage() {
  const locale = useLocale();
  const t = authCopy[locale];
  const { login, loading, error, user, clearError } = useAuthStore();
  const navigate = useNavigate();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");

  useEffect(() => {
    if (user) navigate("/");
  }, [user, navigate]);

  useEffect(() => {
    clearError();
  }, [clearError]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await login(email, password);
  };

  return (
    <AuthFormLayout
      title={t.signIn}
      subtitle={t.engine}
      error={error ? (locale === "vi" ? t.loginError : error) : null}
      submitLabel={t.signIn}
      submitLoadingLabel={t.signingIn}
      submitIcon={LogIn}
      loading={loading}
      onSubmit={handleSubmit}
      footerText={t.noAccount}
      footerLinkText={t.createOne}
      footerLinkTo="/register"
    >
      <div>
        <label htmlFor="login-email" className={formLabelClass}>
          {t.email}
        </label>
        <input
          id="login-email"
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
        <label htmlFor="login-password" className={formLabelClass}>
          {t.password}
        </label>
        <input
          id="login-password"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          className={formInputClass}
          placeholder="••••••••"
          autoComplete="current-password"
          required
        />
      </div>
    </AuthFormLayout>
  );
}
