using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.Json.Serialization.Metadata;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Contract.View;

namespace KitX.ToolKit.View.Server;

/// <summary>
/// The one place the wire's JSON is configured, so the server and every client it has agree
/// byte-for-byte about what a message looks like.
/// </summary>
/// <remarks>
/// <para><b>Why a shared instance rather than each side building its own.</b>
/// <c>ViewWireNamesTests</c> already pins that no property name depends on a naming policy, and
/// that every <c>[JsonDerivedType]</c> discriminator is the lowercase word the wire expects. Both
/// of those are facts about the contract, and both are the kind of fact that stays true while two
/// sides quietly disagree anyway — a client that passes <c>JsonSerializerDefaults.Web</c> and a
/// server that passes <c>null</c> agree on every name (that is what the test proves) and would
/// still differ the moment a converter is involved. <see cref="Options"/> is the instance both
/// sides are meant to use, so there is one answer rather than a rule to remember.</para>
///
/// <para><b>Case-insensitive on read, exact on write.</b> Reading case-insensitively costs nothing
/// and turns "the peer capitalised it" from a dropped connection into a working one; writing is
/// driven by the <c>[JsonPropertyName]</c> attributes, so it cannot drift.</para>
///
/// <para><b>The enum converter is not decoration.</b> <see cref="LifecycleState"/> is an
/// <see cref="int"/> on the wire by default, and <c>toolkits</c> carries it. Every other place this
/// repository serialises a <see cref="LifecycleState"/> (<c>SurfaceStore</c>,
/// <c>ToolkitStateFile</c>, <c>ToolkitConfigSerializer</c>) registers
/// <see cref="JsonStringEnumConverter"/>, so a client written against those files would see
/// <c>"state": "Enabled"</c> there and <c>"state": 1</c> here. One of the two has to be wrong, and
/// the one that is already written to disk in three formats is not going to change.</para>
///
/// <para><b>Source-generated metadata first, reflection behind it.</b> <see cref="ViewWireJsonContext"/>
/// is a <c>[JsonSerializable]</c> context for every message, element and envelope type on this wire;
/// it is what a Native AOT build would need, and it removes the reflective walk from the hot path.
/// It is <em>combined</em> with <see cref="DefaultJsonTypeInfoResolver"/> rather than replacing it,
/// and that is deliberate: this file's <see cref="Options"/> is also used by tests to serialise
/// anonymous objects (a frame without an id, a toolkits payload written by hand), and a resolver that
/// knew only the registered types would throw on them. The context answers first for the types the
/// wire actually carries; everything else keeps working exactly as before, which is the property a
/// wire format needs most — the bytes do not change.</para>
/// </remarks>
public static class ViewWire
{
    /// <summary>The serializer options every frame on this wire is written and read with.</summary>
    /// <remarks>
    /// <para><b><see cref="JsonIgnoreCondition.WhenWritingNull"/> is here for the envelope, and it
    /// taxes the payload.</b> A push has no id, and a frame that wrote <c>"id": null</c> would invite
    /// a client to match the push to a request it never made — so null members are omitted, and the
    /// envelope gets shorter for free.</para>
    ///
    /// <para><b>The tax is that a surface element's nullable fields are omitted too.</b>
    /// <c>format</c>, <c>role</c> and <c>name</c> are <see langword="null"/> on most elements, and
    /// with this setting they do not appear on the wire at all:
    /// <c>{ "type": "Text", "row": 1, "weight": 1, "key": "title" }</c>. Every one of those fields
    /// reads back as null either way, so <em>today the two spellings mean the same thing</em>.</para>
    ///
    /// <para><b>That equivalence is the thing to re-check, not the setting.</b> The day an element
    /// field is added whose null and whose absence mean different things — "not specified, use the
    /// default" versus "explicitly cleared" — this setting starts lying, and the symptom will be a
    /// renderer that shows a default where an author cleared it. If that day comes, the fix is to
    /// move the condition onto the envelope:
    /// <see cref="ViewFrame.Id"/> carries its own
    /// <see cref="JsonIgnoreAttribute.Condition"/> so the envelope's rule is stated where the envelope
    /// is, and dropping this setting would then leave the envelope unchanged while the payload starts
    /// writing nulls. That paragraph is the only place that says so.</para>
    /// </remarks>
    public static readonly JsonSerializerOptions Options = new()
    {
        PropertyNameCaseInsensitive = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        Converters = { new JsonStringEnumConverter() },
        TypeInfoResolver = JsonTypeInfoResolver.Combine(
            ViewWireJsonContext.Default,
            new DefaultJsonTypeInfoResolver()),
    };
}

/// <summary>
/// The wire's types, as metadata generated at build time.
/// </summary>
/// <remarks>
/// <para><b>Mirrors <see cref="ViewWire.Options"/>, and has to.</b> Source-generated metadata is built
/// from these settings, not from whatever <c>JsonSerializerOptions</c> instance is passed at the call
/// site: a context that omitted <c>DefaultIgnoreCondition</c> would write <c>"format": null</c> while
/// the options asked it not to, and the difference would only appear in the bytes. <c>ViewWireOptionsTests</c>
/// asserts the absence of those fields, which is what keeps the two in step.</para>
///
/// <para><b>Every message, envelope and element type is listed.</b> The polymorphic base is not enough
/// on its own: the generator needs to see each concrete type to emit its metadata, and a type it has
/// never seen would fall to the reflection resolver — correct, but no longer the generated path this
/// context exists for.</para>
/// </remarks>
[JsonSourceGenerationOptions(
    PropertyNameCaseInsensitive = true,
    DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    UseStringEnumConverter = true)]
[JsonSerializable(typeof(ViewFrame))]
[JsonSerializable(typeof(ViewMessage))]
[JsonSerializable(typeof(ConnectMessage))]
[JsonSerializable(typeof(WelcomeMessage))]
[JsonSerializable(typeof(DeltaMessage))]
[JsonSerializable(typeof(SurfaceMessage))]
[JsonSerializable(typeof(ClearedMessage))]
[JsonSerializable(typeof(CommandMessage))]
[JsonSerializable(typeof(AckedReply))]
[JsonSerializable(typeof(RejectedReply))]
[JsonSerializable(typeof(ListMessage))]
[JsonSerializable(typeof(ToolkitsMessage))]
[JsonSerializable(typeof(SurfaceDocument))]
[JsonSerializable(typeof(SurfaceTextElement))]
[JsonSerializable(typeof(SurfaceButtonElement))]
[JsonSerializable(typeof(SurfaceInputElement))]
[JsonSerializable(typeof(SurfaceNumberElement))]
[JsonSerializable(typeof(SurfaceSelectElement))]
[JsonSerializable(typeof(SurfaceSwitchElement))]
[JsonSerializable(typeof(SurfaceListElement))]
internal sealed partial class ViewWireJsonContext : JsonSerializerContext
{
}
