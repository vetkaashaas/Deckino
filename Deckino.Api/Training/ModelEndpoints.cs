using System.Buffers.Binary;
using System.Collections.Concurrent;
using System.Net;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;
using Amazon.S3;
using Amazon.S3.Model;

namespace Deckino.Api.Training;

// The scanner's models, published by the Toolbox (ModelPublishService) into the training bucket: the files under
// models/<kind>/<version>/, then models/<kind>/schema-<n>/latest.json naming them. An app asks for the newest model
// its code can run (the schema it was built with) and downloads the files straight from the bucket with presigned
// URLs: bucket egress is free on Railway, the API's is not. Without the bucket configured the endpoint answers 404.
public static partial class ModelEndpoints
{
    private static readonly string[] Kinds = ["artwork", "extractor", "set"];
    // Checked when a download starts, not while it runs; the app asks again on its next start.
    private static readonly TimeSpan UrlLifetime = TimeSpan.FromMinutes(30);
    private static readonly TimeSpan PointerLifetime = TimeSpan.FromMinutes(1);
    private static readonly ConcurrentDictionary<string, (DateTime ReadUtc, ModelPointer? Pointer)> Pointers = new();
    private static readonly ConcurrentDictionary<string, Lazy<Task<SetEmbeddingIndex?>>> SetIndexes = new();
    private static readonly JsonSerializerOptions PointerJson = new(JsonSerializerDefaults.Web);

    [GeneratedRegex("^[A-Za-z0-9_.-]+$")]
    private static partial Regex SafeVersion();

    public static void MapModelEndpoints(this WebApplication app, TrainingBucket? bucket)
    {
        // Anonymous: signed out, the app scans too. The global per-client limit covers it (one call per start).
        app.MapGet("/api/models/{kind}", async (string kind, int schema, CancellationToken ct) =>
        {
            if (bucket is null || !Kinds.Contains(kind) || schema is < 1 or > 1000) return Results.NotFound();
            var pointer = await LatestAsync(bucket, kind, schema, ct);
            if (pointer is null) return Results.NotFound();
            var expires = DateTime.UtcNow + UrlLifetime;
            return Results.Ok(new ModelRelease(pointer.ModelVersion, pointer.Files.Select(file => new ModelReleaseFile(
                file.Name, file.Bytes, file.Md5, bucket.Client.GetPreSignedURL(new GetPreSignedUrlRequest
                {
                    BucketName = bucket.Name,
                    Key = $"models/{kind}/{pointer.ModelVersion}/{file.Name}",
                    Verb = HttpVerb.GET,
                    Expires = expires,
                }))).ToList()));
        }).Produces<ModelRelease>();

        // Reference embeddings for a locked card's candidate printings, matching the exact set model version the phone
        // is running. Loaded from the bucket once per version and kept in memory (only the 2 newest versions).
        app.MapPost("/api/models/set/embeddings", async (SetEmbeddingsRequest request, CancellationToken ct) =>
        {
            if (bucket is null || string.IsNullOrEmpty(request.Version)
                || !SafeVersion().IsMatch(request.Version) || request.Version.Contains("..", StringComparison.Ordinal))
                return Results.NotFound();
            if (request.PrintingIds.Count is 0 or > 256)
                return Results.BadRequest();
            var index = await LoadSetIndexAsync(bucket, request.Version, ct);
            if (index is null) return Results.NotFound();
            var embeddings = new List<PrintingEmbedding>(request.PrintingIds.Count);
            foreach (var printingId in request.PrintingIds.Distinct())
            {
                if (!index.ByPrinting.TryGetValue(printingId, out var faces)) continue;
                foreach (var (faceIndex, row) in faces)
                {
                    var vector = Convert.ToBase64String(index.Data, index.DataOffset + row * index.RowBytes, index.RowBytes);
                    embeddings.Add(new PrintingEmbedding(printingId, faceIndex, vector));
                }
            }
            return Results.Ok(new SetEmbeddingsResponse(index.Dimension, embeddings, index.ConfidenceScale));
        }).Produces<SetEmbeddingsResponse>();
    }

    // Cached a minute: every app start asks, and a publish can wait that long to show.
    private static async Task<ModelPointer?> LatestAsync(TrainingBucket bucket, string kind, int schema, CancellationToken ct)
    {
        var key = $"models/{kind}/schema-{schema}/latest.json";
        if (Pointers.TryGetValue(key, out var cached) && DateTime.UtcNow - cached.ReadUtc < PointerLifetime) return cached.Pointer;
        ModelPointer? pointer;
        try
        {
            using var response = await bucket.Client.GetObjectAsync(bucket.Name, key, ct);
            pointer = await JsonSerializer.DeserializeAsync<ModelPointer>(response.ResponseStream, PointerJson, ct);
        }
        catch (AmazonS3Exception error) when (error.StatusCode == HttpStatusCode.NotFound)
        {
            pointer = null;
        }
        Pointers[key] = (DateTime.UtcNow, pointer);
        return pointer;
    }

    private static async Task<SetEmbeddingIndex?> LoadSetIndexAsync(TrainingBucket bucket, string version, CancellationToken ct)
    {
        var lazy = SetIndexes.GetOrAdd(version, v => new Lazy<Task<SetEmbeddingIndex?>>(() => FetchSetIndexAsync(bucket, v)));
        SetEmbeddingIndex? index;
        try
        {
            index = await lazy.Value.WaitAsync(ct);
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch
        {
            // Transient S3 failure: don't pin a faulted task in the cache.
            SetIndexes.TryRemove(KeyValuePair.Create(version, lazy));
            throw;
        }
        if (index is null)
        {
            SetIndexes.TryRemove(KeyValuePair.Create(version, lazy));
            return null;
        }
        // Keep at most 2 versions in RAM (the current release + the previous one during a rollout).
        if (SetIndexes.Count > 2)
        {
            foreach (var key in SetIndexes.Keys.Where(k => k != version).OrderBy(k => k, StringComparer.Ordinal).Take(SetIndexes.Count - 2))
                SetIndexes.TryRemove(key, out _);
        }
        return index;
    }

    private static async Task<SetEmbeddingIndex?> FetchSetIndexAsync(TrainingBucket bucket, string version)
    {
        SetEmbeddingMeta? meta;
        try
        {
            using var metaResponse = await bucket.Client.GetObjectAsync(bucket.Name, $"models/set/{version}/printing-embeddings.json");
            meta = await JsonSerializer.DeserializeAsync<SetEmbeddingMeta>(metaResponse.ResponseStream, PointerJson);
        }
        catch (AmazonS3Exception error) when (error.StatusCode == HttpStatusCode.NotFound)
        {
            return null;
        }
        if (meta is null || meta.Dimension <= 0 || meta.Keys.Count == 0 || meta.Dtype != "float16") return null;
        var confidenceScale = meta.ConfidenceScale ?? 30d;
        if (!double.IsFinite(confidenceScale) || confidenceScale is <= 0 or > 30) return null;

        byte[] npy;
        try
        {
            using var npyResponse = await bucket.Client.GetObjectAsync(bucket.Name, $"models/set/{version}/printing-embeddings.npy");
            using var buffer = new MemoryStream((int)Math.Clamp(npyResponse.ContentLength, 0, 128 * 1024 * 1024));
            await npyResponse.ResponseStream.CopyToAsync(buffer);
            npy = buffer.ToArray();
        }
        catch (AmazonS3Exception error) when (error.StatusCode == HttpStatusCode.NotFound)
        {
            return null;
        }

        // NumPy .npy format: 6-byte magic (\x93NUMPY), major, minor, then 2-byte (v1) or 4-byte (v2+) LE header length.
        if (npy.Length < 10 || npy[0] != 0x93 || npy[1] != (byte)'N' || npy[2] != (byte)'U' || npy[3] != (byte)'M' || npy[4] != (byte)'P' || npy[5] != (byte)'Y')
            return null;
        var major = npy[6];
        if (major != 1 && npy.Length < 12) return null;
        long dataOffset = major == 1
            ? 10L + BinaryPrimitives.ReadUInt16LittleEndian(npy.AsSpan(8, 2))
            : 12L + BinaryPrimitives.ReadUInt32LittleEndian(npy.AsSpan(8, 4));
        var rowBytes = meta.Dimension * 2;
        if (dataOffset < 10 || dataOffset > int.MaxValue || dataOffset + (long)meta.Keys.Count * rowBytes > npy.Length)
            return null;

        var byPrinting = new Dictionary<Guid, List<(int FaceIndex, int Row)>>(meta.Keys.Count);
        for (var row = 0; row < meta.Keys.Count; row++)
        {
            var key = meta.Keys[row];
            var colon = key.LastIndexOf(':');
            if (colon <= 0) continue;
            if (!Guid.TryParse(key.AsSpan(0, colon), out var printingId)) continue;
            if (!int.TryParse(key.AsSpan(colon + 1), out var faceIndex)) continue;
            if (!byPrinting.TryGetValue(printingId, out var list))
            {
                list = new List<(int, int)>(1);
                byPrinting[printingId] = list;
            }
            list.Add((faceIndex, row));
        }
        return new SetEmbeddingIndex(meta.Dimension, rowBytes, (int)dataOffset, npy, byPrinting, confidenceScale);
    }

    private sealed record SetEmbeddingMeta(
        int Dimension,
        string Dtype,
        List<string> Keys,
        [property: JsonPropertyName("set_schema_version")] int SetSchemaVersion,
        [property: JsonPropertyName("confidence_scale")] double? ConfidenceScale = null);

    private sealed record SetEmbeddingIndex(
        int Dimension,
        int RowBytes,
        int DataOffset,
        byte[] Data,
        Dictionary<Guid, List<(int FaceIndex, int Row)>> ByPrinting,
        double ConfidenceScale);
}

// latest.json as the Toolbox writes it.
public sealed record ModelPointer(string ModelVersion, int Schema, List<ModelPointerFile> Files);

public sealed record ModelPointerFile(string Name, long Bytes, string Sha256, string Md5);

public sealed record ModelRelease(string ModelVersion, List<ModelReleaseFile> Files);

public sealed record ModelReleaseFile(string Name, long Bytes, string Md5, string Url);

public sealed record SetEmbeddingsRequest(string Version, List<Guid> PrintingIds);

public sealed record PrintingEmbedding(Guid PrintingId, int FaceIndex, string Vector);

public sealed record SetEmbeddingsResponse(int Dimension, List<PrintingEmbedding> Embeddings, double ConfidenceScale);
