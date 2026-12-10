// These stubs make credential access and the unrelated self-test fail closed.
namespace Windows.Security.Credentials {
    public sealed class PasswordCredential {
        public PasswordCredential(string resource, string account, string password) => throw new System.InvalidOperationException("vault prohibited");
        public string Password => throw new System.InvalidOperationException("vault prohibited");
        public void RetrievePassword() => throw new System.InvalidOperationException("vault prohibited");
    }
    public sealed class PasswordVault {
        public PasswordCredential Retrieve(string resource, string account) => throw new System.InvalidOperationException("vault prohibited");
        public void Add(PasswordCredential credential) => throw new System.InvalidOperationException("vault prohibited");
        public void Remove(PasswordCredential credential) => throw new System.InvalidOperationException("vault prohibited");
    }
}
namespace Quotra.WinUI.Services {
    internal static class CommandCodeUsageSelfTest { public static bool Run() => throw new System.InvalidOperationException("self test prohibited"); }
}
