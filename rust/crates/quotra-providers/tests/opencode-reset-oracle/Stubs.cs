// Fail closed if the linked provider ever attempts credential access or logging.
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
    internal static class Log {
        public static void Write(string message) => throw new System.InvalidOperationException("logging prohibited");
        public static void Write(System.Exception ex, string message) => throw new System.InvalidOperationException("logging prohibited");
    }
}
