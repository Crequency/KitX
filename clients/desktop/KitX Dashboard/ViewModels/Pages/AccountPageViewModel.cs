using System;
using System.Reactive;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using Avalonia.Threading;
using KitX.Dashboard.Node;
using ReactiveUI;

namespace KitX.Dashboard.ViewModels.Pages;

/// <summary>
/// M0 desktop spike: the first page wired to the Rust Node boundary.
/// It talks only to <see cref="INodeClient"/> and deliberately derives from
/// <see cref="ReactiveObject"/> instead of <c>ViewModelBase</c> (whose imports still
/// pull in retired KitX.Core.Contract types). No KitX.Core / Workflow / Standard
/// namespace is referenced here.
/// </summary>
internal class AccountPageViewModel : ReactiveObject
{
    private const int RequestTimeoutSeconds = 15;

    private readonly INodeClient _nodeClient;

    private string _name = "KitX";
    private bool _isBusy;
    private string _connectionStateText;
    private string? _resultMessage;
    private string? _errorMessage;

    public AccountPageViewModel(INodeClient nodeClient)
    {
        _nodeClient = nodeClient;
        _connectionStateText = FormatState(nodeClient.State);

        _nodeClient.StateChanged += OnNodeStateChanged;

        TestConnectionCommand = ReactiveCommand.CreateFromTask(RunConnectionCheckAsync);
    }

    public string Name
    {
        get => _name;
        set => this.RaiseAndSetIfChanged(ref _name, value);
    }

    public bool IsBusy
    {
        get => _isBusy;
        private set => this.RaiseAndSetIfChanged(ref _isBusy, value);
    }

    public string ConnectionStateText
    {
        get => _connectionStateText;
        private set => this.RaiseAndSetIfChanged(ref _connectionStateText, value);
    }

    public string? ResultMessage
    {
        get => _resultMessage;
        private set
        {
            this.RaiseAndSetIfChanged(ref _resultMessage, value);
            this.RaisePropertyChanged(nameof(HasResult));
        }
    }

    public string? ErrorMessage
    {
        get => _errorMessage;
        private set
        {
            this.RaiseAndSetIfChanged(ref _errorMessage, value);
            this.RaisePropertyChanged(nameof(HasError));
        }
    }

    public bool HasResult => !string.IsNullOrEmpty(ResultMessage);

    public bool HasError => !string.IsNullOrEmpty(ErrorMessage);

    public ReactiveCommand<Unit, Unit> TestConnectionCommand { get; }

    private async Task RunConnectionCheckAsync()
    {
        if (IsBusy)
            return;

        IsBusy = true;
        ResultMessage = null;
        ErrorMessage = null;

        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(RequestTimeoutSeconds));

        try
        {
            await _nodeClient.ConnectAsync(timeout.Token);

            var result = await _nodeClient.InvokeAsync(NodeInvocationRequest.ForGreet(Name), timeout.Token);

            if (result.IsSuccess)
                ResultMessage = ReadGreetMessage(result.Output)
                    ?? "Node 返回成功，但结果里没有字符串字段 message。";
            else
                ErrorMessage = FormatApiError(result.Error);
        }
        catch (NodeTransportException ex)
        {
            ErrorMessage = $"Node 不可用 [{ex.ErrorCode}]：{ex.Message}";
        }
        catch (OperationCanceledException)
        {
            ErrorMessage = $"调用超时或已取消（{RequestTimeoutSeconds} 秒）。";
        }
        catch (Exception ex)
        {
            ErrorMessage = $"调用失败：{ex.Message}";
        }
        finally
        {
            IsBusy = false;
            ConnectionStateText = FormatState(_nodeClient.State);
        }
    }

    private void OnNodeStateChanged(object? sender, NodeConnectionStateChangedEventArgs e)
    {
        if (Dispatcher.UIThread.CheckAccess())
            ConnectionStateText = FormatState(e.State);
        else
            Dispatcher.UIThread.Post(() => ConnectionStateText = FormatState(e.State));
    }

    private static string FormatState(NodeConnectionState state) =>
        state switch
        {
            NodeConnectionState.Connected => "Node：已连接",
            NodeConnectionState.Connecting => "Node：正在连接…",
            NodeConnectionState.Faulted => "Node：连接异常",
            _ => "Node：未连接",
        };

    private static string? ReadGreetMessage(JsonElement? output)
    {
        if (output is null)
            return null;

        var value = output.Value;

        if (value.ValueKind == JsonValueKind.Object
            && value.TryGetProperty("message", out var message)
            && message.ValueKind == JsonValueKind.String)
            return message.GetString();

        return null;
    }

    private static string FormatApiError(NodeApiError? error)
    {
        if (error is null)
            return "Node 调用失败，但没有返回错误信息。";

        return error.Retryable
            ? $"Node 调用失败 [{error.Code}]：{error.Message}（可重试）"
            : $"Node 调用失败 [{error.Code}]：{error.Message}";
    }
}
