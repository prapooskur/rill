"""Black-box compatibility, persistence, integrity and browser gateway tests."""
import base64
import concurrent.futures
import hashlib
import os
from pathlib import Path
import socket
import subprocess
import time
import xml.etree.ElementTree as ET

import boto3
from botocore.config import Config
from botocore.exceptions import ClientError
import pytest
import requests

ACCESS = 'test-access'
SECRET = 'test-secret-at-least-sixteen'
BINARY = Path(os.getenv('POCKET_BINARY', 'target/release/pocket')).resolve()

class Server:
    def __init__(self, directory):
        self.directory = directory
        with socket.socket() as s:
            s.bind(('127.0.0.1', 0))
            self.port = s.getsockname()[1]
        self.url = f'http://127.0.0.1:{self.port}'
        self.env = dict(os.environ, POCKET_ADDR=f'127.0.0.1:{self.port}',
                        POCKET_ACCESS_KEY=ACCESS, POCKET_SECRET_KEY=SECRET,
                        POCKET_DATA=str(directory))
        self.start()
    def start(self):
        self.process = subprocess.Popen([BINARY], env=self.env, stdout=subprocess.DEVNULL)
        for _ in range(100):
            if self.process.poll() is not None:
                raise RuntimeError('server exited')
            try:
                if requests.get(self.url+'/_health', timeout=.2).status_code == 200:
                    return
            except requests.RequestException:
                pass
            time.sleep(.05)
        raise RuntimeError('server did not start')
    def stop(self):
        self.process.terminate()
        self.process.wait(timeout=35)
    def client(self, **kwargs):
        return boto3.client('s3', endpoint_url=self.url, aws_access_key_id=ACCESS,
                            aws_secret_access_key=SECRET, region_name='us-east-1',
                            config=Config(signature_version='s3v4', retries={'max_attempts':0},
                                          s3={'addressing_style':'path'}, **kwargs))
    def login(self):
        session = requests.Session()
        r = session.post(self.url+'/_ui/login', json={'access': ACCESS, 'secret': SECRET},
                         headers={'X-Pocket-Request': '1'}, timeout=5)
        assert r.status_code == 204
        return session
    def web(self, method, path='', **kwargs):
        headers=kwargs.pop('headers',{})
        headers.setdefault('X-Pocket-Request','1')
        return self.login().request(method,self.url+'/_ui/s3/'+path,headers=headers,timeout=30,**kwargs)

@pytest.fixture
def server(tmp_path):
    s=Server(tmp_path)
    yield s
    s.stop()

@pytest.fixture
def client(server):
    c=server.client()
    c.create_bucket(Bucket='test-bucket')
    return c

def error(code, call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response['Error']['Code']==code


def test_authentication_and_presigning(server,client):
    assert requests.get(server.url).status_code==403
    bad=boto3.client('s3',endpoint_url=server.url,aws_access_key_id=ACCESS,aws_secret_access_key='wrong',region_name='us-east-1')
    error('SignatureDoesNotMatch',bad.list_buckets)
    client.put_object(Bucket='test-bucket',Key='hello',Body=b'world')
    url=client.generate_presigned_url('get_object',Params={'Bucket':'test-bucket','Key':'hello'},ExpiresIn=60)
    assert requests.get(url).content==b'world'
    assert requests.get(url.replace('/hello?','/other?')).status_code==403
    put=client.generate_presigned_url('put_object',Params={'Bucket':'test-bucket','Key':'via-url'},ExpiresIn=60)
    assert requests.put(put,data=b'presigned').status_code==200
    assert client.get_object(Bucket='test-bucket',Key='via-url')['Body'].read()==b'presigned'


def test_default_sdk_checksum_metadata_ranges(client):
    data=os.urandom(1024*1024+333)
    put=client.put_object(Bucket='test-bucket',Key='dir/space + café <&>.bin',Body=data,ContentType='application/test',Metadata={'hello':'world'})
    get=client.get_object(Bucket='test-bucket',Key='dir/space + café <&>.bin')
    assert get['Body'].read()==data
    assert get['ETag']==put['ETag'] and get['Metadata']=={'hello':'world'}
    assert get['ContentType']=='application/test'
    for r,expected in [('bytes=5-19',data[5:20]),('bytes=-9',data[-9:]),('bytes=100-',data[100:]),('bytes=-9999999',data)]:
        out=client.get_object(Bucket='test-bucket',Key='dir/space + café <&>.bin',Range=r)
        assert out['ResponseMetadata']['HTTPStatusCode']==206
        assert out['Body'].read()==expected
    error('InvalidRange',client.get_object,Bucket='test-bucket',Key='dir/space + café <&>.bin',Range='bytes=99999999-')
    error('304',client.get_object,Bucket='test-bucket',Key='dir/space + café <&>.bin',IfNoneMatch=put['ETag'])
    error('PreconditionFailed',client.put_object,Bucket='test-bucket',Key='dir/space + café <&>.bin',Body=b'wrong',IfNoneMatch='*')


def test_bad_digest_atomicity(client):
    client.put_object(Bucket='test-bucket',Key='object',Body=b'original')
    error('BadDigest',client.put_object,Bucket='test-bucket',Key='object',Body=b'replacement',ContentMD5=base64.b64encode(b'0'*16).decode())
    error('BadDigest',client.put_object,Bucket='test-bucket',Key='object',Body=b'replacement',ChecksumSHA256=base64.b64encode(b'0'*32).decode())
    assert client.get_object(Bucket='test-bucket',Key='object')['Body'].read()==b'original'


def test_arbitrary_keys_and_paginated_listing(client):
    keys=['a','a/b','a/c','a/z/x','b','../escape','/absolute','.hidden','x//y','unicode/été','zero/']
    for k in keys:client.put_object(Bucket='test-bucket',Key=k,Body=k.encode())
    got=[]
    for page in client.get_paginator('list_objects_v2').paginate(Bucket='test-bucket',PaginationConfig={'PageSize':2}):
        got += [o['Key'] for o in page.get('Contents',[])]
    assert got==sorted(keys)
    got=[];prefixes=[]
    for page in client.get_paginator('list_objects_v2').paginate(Bucket='test-bucket',Delimiter='/',PaginationConfig={'PageSize':1}):
        got += [o['Key'] for o in page.get('Contents',[])]
        prefixes += [o['Prefix'] for o in page.get('CommonPrefixes',[])]
    assert got==['.hidden','a','b']
    assert prefixes==['../','/','a/','unicode/','x/','zero/']
    for k in keys:assert client.get_object(Bucket='test-bucket',Key=k)['Body'].read()==k.encode()


def test_copy_delete_and_empty_objects(client):
    client.put_object(Bucket='test-bucket',Key='empty',Body=b'')
    assert client.get_object(Bucket='test-bucket',Key='empty')['Body'].read()==b''
    client.put_object(Bucket='test-bucket',Key='source',Body=b'copy me',Metadata={'x':'y'})
    client.copy_object(Bucket='test-bucket',Key='copy',CopySource={'Bucket':'test-bucket','Key':'source'})
    assert client.get_object(Bucket='test-bucket',Key='copy')['Metadata']=={'x':'y'}
    client.copy_object(Bucket='test-bucket',Key='copy',CopySource={'Bucket':'test-bucket','Key':'source'},MetadataDirective='REPLACE',Metadata={'new':'value'})
    assert client.head_object(Bucket='test-bucket',Key='copy')['Metadata']=={'new':'value'}
    error('BucketNotEmpty',client.delete_bucket,Bucket='test-bucket')
    result=client.delete_objects(Bucket='test-bucket',Delete={'Objects':[{'Key':k} for k in ['copy','source','empty','missing']]})
    assert len(result['Deleted'])==4
    client.delete_bucket(Bucket='test-bucket')
    error('404',client.head_bucket,Bucket='test-bucket')


def test_multipart_resume_restart(server,client):
    key='large'; data=[os.urandom(5*1024*1024),os.urandom(12345)]
    upload=client.create_multipart_upload(Bucket='test-bucket',Key=key,Metadata={'resumed':'yes'})['UploadId']
    first=client.upload_part(Bucket='test-bucket',Key=key,UploadId=upload,PartNumber=1,Body=data[0])['ETag']
    server.stop();server.start()
    listed=client.list_parts(Bucket='test-bucket',Key=key,UploadId=upload)['Parts']
    assert listed[0]['ETag']==first
    second=client.upload_part(Bucket='test-bucket',Key=key,UploadId=upload,PartNumber=2,Body=data[1])['ETag']
    error('InvalidPartOrder',client.complete_multipart_upload,Bucket='test-bucket',Key=key,UploadId=upload,MultipartUpload={'Parts':[{'PartNumber':2,'ETag':second},{'PartNumber':1,'ETag':first}]})
    error('NoSuchUpload',client.list_parts,Bucket='test-bucket',Key='other',UploadId=upload)
    client.complete_multipart_upload(Bucket='test-bucket',Key=key,UploadId=upload,MultipartUpload={'Parts':[{'PartNumber':1,'ETag':first},{'PartNumber':2,'ETag':second}]})
    out=client.get_object(Bucket='test-bucket',Key=key)
    assert out['Body'].read()==b''.join(data) and out['Metadata']=={'resumed':'yes'}
    server.stop();server.start()
    assert client.get_object(Bucket='test-bucket',Key=key)['Body'].read()==b''.join(data)


def test_multipart_sdk_transfer(client,tmp_path):
    path=tmp_path/'source.bin';path.write_bytes(os.urandom(18*1024*1024))
    client.upload_file(str(path),'test-bucket','sdk-upload')
    client.download_file('test-bucket','sdk-upload',str(tmp_path/'download.bin'))
    assert hashlib.sha256(path.read_bytes()).digest()==hashlib.sha256((tmp_path/'download.bin').read_bytes()).digest()


def test_multipart_abort(client):
    upload=client.create_multipart_upload(Bucket='test-bucket',Key='abort')['UploadId']
    client.upload_part(Bucket='test-bucket',Key='abort',UploadId=upload,PartNumber=1,Body=b'x')
    assert client.list_multipart_uploads(Bucket='test-bucket')['Uploads'][0]['UploadId']==upload
    client.abort_multipart_upload(Bucket='test-bucket',Key='abort',UploadId=upload)
    error('NoSuchUpload',client.list_parts,Bucket='test-bucket',Key='abort',UploadId=upload)


def test_concurrent_conditional_creation(client):
    def put(n):
        try:client.put_object(Bucket='test-bucket',Key='race',Body=str(n).encode(),IfNoneMatch='*');return True
        except ClientError as e:assert e.response['Error']['Code']=='PreconditionFailed';return False
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool: assert sum(pool.map(put,range(16)))==1


def test_gateway_auth_csrf_download(server,client):
    assert requests.get(server.url+'/_ui/s3/').status_code==401
    r=requests.get(server.url+'/_ui/')
    assert r.status_code == 200
    assert requests.get(server.url+'/_ui/', headers={'Sec-Fetch-Site': 'cross-site'}).status_code == 200
    assert '<title>Rill' in r.text
    # Keep the full browser workspace lightweight on the wire.
    compressed_size = 0
    for asset in ('', 'app.js'):
        with requests.get(server.url+'/_ui/'+asset,
                          headers={'Accept-Encoding': 'gzip'}, stream=True) as response:
            assert response.status_code == 200
            assert response.headers['Content-Encoding'] == 'gzip'
            compressed_size += len(response.raw.read())
    assert compressed_size < 16 * 1024
    assert 'frame-ancestors' in r.headers['Content-Security-Policy']
    assert server.login().put(server.url+'/_ui/s3/test-bucket/evil',data='evil').status_code==403
    assert server.web('PUT','test-bucket/evil',headers={'Sec-Fetch-Site':'cross-site'},data='evil').status_code==403
    assert server.web('PUT','test-bucket/web.html',data=b'<script>alert(1)</script>').status_code==200
    r=server.web('GET','test-bucket/web.html')
    assert r.headers['Content-Disposition']=='attachment'
    assert r.headers['Content-Type']=='application/octet-stream'
    assert client.get_object(Bucket='test-bucket',Key='web.html')['Body'].read()==r.content
    client.put_object(Bucket='test-bucket', Key='cached.txt', Body=b'private', CacheControl='public, max-age=3600')
    assert server.web('GET', 'test-bucket/cached.txt').headers['Cache-Control'] == 'no-store'


def test_disconnect_keeps_previous_object(server,client):
    client.put_object(Bucket='test-bucket',Key='disconnect',Body=b'previous')
    token=server.login().cookies.get('pocket_session')
    s=socket.create_connection(('127.0.0.1',server.port))
    s.sendall((f'PUT /_ui/s3/test-bucket/disconnect HTTP/1.1\r\nHost: localhost\r\nCookie: pocket_session={token}\r\nX-Pocket-Request: 1\r\nContent-Length: 9999999\r\n\r\n').encode()+b'partial')
    s.close();time.sleep(.1)
    assert client.get_object(Bucket='test-bucket',Key='disconnect')['Body'].read()==b'previous'


def test_exclusive_storage_lock(server):
    p=subprocess.run([BINARY],env=server.env,capture_output=True,timeout=5)
    assert p.returncode!=0 and b'already in use' in p.stderr


def test_dates_if_range_and_part_copy(server,client):
    from datetime import datetime, timezone
    data=b'abcdef'*1024
    etag=client.put_object(Bucket='test-bucket',Key='source',Body=data)['ETag']
    future=datetime(2099,1,1,tzinfo=timezone.utc)
    past=datetime(2000,1,1,tzinfo=timezone.utc)
    error('304',client.get_object,Bucket='test-bucket',Key='source',IfModifiedSince=future)
    error('412',client.head_object,Bucket='test-bucket',Key='source',IfUnmodifiedSince=past)
    assert server.web('GET','test-bucket/source',headers={'Range':'bytes=3-6','If-Range':etag}).content==data[3:7]
    r=server.web('GET','test-bucket/source',headers={'Range':'bytes=3-6','If-Range':'"outdated"'})
    assert r.status_code==200 and r.content==data
    upload=client.create_multipart_upload(Bucket='test-bucket',Key='copy-part',ChecksumAlgorithm='CRC32')['UploadId']
    part=client.upload_part_copy(Bucket='test-bucket',Key='copy-part',UploadId=upload,PartNumber=1,CopySource={'Bucket':'test-bucket','Key':'source'},CopySourceRange='bytes=3-99')['CopyPartResult']
    client.complete_multipart_upload(Bucket='test-bucket',Key='copy-part',UploadId=upload,MultipartUpload={'Parts':[{'PartNumber':1,'ETag':part['ETag']}]})
    assert client.get_object(Bucket='test-bucket',Key='copy-part')['Body'].read()==data[3:100]


def test_upload_listing_pagination_and_garbage_collection(server,client):
    ids=[]
    for key in ['a','a','b','nested/c']:
        ids.append((key,client.create_multipart_upload(Bucket='test-bucket',Key=key)['UploadId']))
    listed=[]
    for page in client.get_paginator('list_multipart_uploads').paginate(Bucket='test-bucket',PaginationConfig={'PageSize':1}):
        listed += [(u['Key'],u['UploadId']) for u in page.get('Uploads',[])]
    assert listed==sorted(ids)
    for key,id in ids:
        client.abort_multipart_upload(Bucket='test-bucket',Key=key,UploadId=id)
    upload=client.create_multipart_upload(Bucket='test-bucket',Key='subset')['UploadId']
    first=client.upload_part(Bucket='test-bucket',Key='subset',UploadId=upload,PartNumber=1,Body=b'first')['ETag']
    client.upload_part(Bucket='test-bucket',Key='subset',UploadId=upload,PartNumber=2,Body=b'unused')
    client.complete_multipart_upload(Bucket='test-bucket',Key='subset',UploadId=upload,MultipartUpload={'Parts':[{'PartNumber':1,'ETag':first}]})
    assert len(list((server.directory/'blobs').iterdir()))==1
    server.stop()
    (server.directory/'blobs'/'abandoned').write_bytes(b'unreferenced')
    server.start()
    assert len(list((server.directory/'blobs').iterdir()))==1
    assert client.get_object(Bucket='test-bucket',Key='subset')['Body'].read()==b'first'


def test_asset_compression_and_revalidation(server):
    for path in ['/_ui/','/_ui/app.js']:
        r=requests.get(server.url+path,headers={'Accept-Encoding':'gzip'})
        assert r.status_code==200 and r.headers['Content-Encoding']=='gzip'
        cached=requests.get(server.url+path,headers={'Accept-Encoding':'gzip','If-None-Match':r.headers['ETag']})
        assert cached.status_code==304 and cached.content==b''


def test_signed_body_tamper_does_not_publish(server,client):
    from botocore.auth import S3SigV4Auth
    from botocore.awsrequest import AWSRequest
    from botocore.credentials import Credentials
    client.put_object(Bucket='test-bucket',Key='signed',Body=b'previous')
    req=AWSRequest(method='PUT',url=server.url+'/test-bucket/signed',data=b'good')
    S3SigV4Auth(Credentials(ACCESS,SECRET),'s3','us-east-1').add_auth(req)
    r=requests.put(req.url,headers=dict(req.headers),data=b'evil')
    assert r.status_code==400 and b'BadDigest' in r.content
    assert client.get_object(Bucket='test-bucket',Key='signed')['Body'].read()==b'previous'


def test_aws_chunked_checksum_trailer(server,client):
    import zlib
    from botocore.auth import S3SigV4Auth
    from botocore.awsrequest import AWSRequest
    from botocore.credentials import Credentials
    class TrailerAuth(S3SigV4Auth):
        def payload(self,request):return 'STREAMING-UNSIGNED-PAYLOAD-TRAILER'
    def upload(checksum):
        data=b'chunked body with trailer'
        body=f'{len(data):x}\r\n'.encode()+data+b'\r\n0\r\nx-amz-checksum-crc32:'+checksum.encode()+b'\r\n\r\n'
        req=AWSRequest(method='PUT',url=server.url+'/test-bucket/trailer',data=body,headers={
            'Content-Encoding':'aws-chunked','x-amz-decoded-content-length':str(len(data)),
            'x-amz-trailer':'x-amz-checksum-crc32','x-amz-sdk-checksum-algorithm':'CRC32'})
        TrailerAuth(Credentials(ACCESS,SECRET),'s3','us-east-1').add_auth(req)
        return requests.put(req.url,headers=dict(req.headers),data=body)
    checksum=base64.b64encode(zlib.crc32(b'chunked body with trailer').to_bytes(4,'big')).decode()
    r=upload(checksum)
    assert r.status_code==200,r.text
    assert client.get_object(Bucket='test-bucket',Key='trailer')['Body'].read()==b'chunked body with trailer'
    r=upload(base64.b64encode(b'0000').decode())
    assert r.status_code==400,r.text
    assert client.get_object(Bucket='test-bucket',Key='trailer')['Body'].read()==b'chunked body with trailer'


def test_unsupported_storage_promises_are_rejected(client):
    for options in [{'ServerSideEncryption':'AES256'}, {'SSECustomerAlgorithm':'AES256','SSECustomerKey':b'k'*32}, {'ObjectLockMode':'GOVERNANCE'}, {'Tagging':'secret=yes'}, {'ACL':'public-read'}]:
        error('NotImplemented',client.put_object,Bucket='test-bucket',Key='unsupported',Body=b'data',**options)
    error('NoSuchKey',client.get_object,Bucket='test-bucket',Key='unsupported')
    error('NotImplemented',client.create_multipart_upload,Bucket='test-bucket',Key='unsupported',SSECustomerAlgorithm='AES256',SSECustomerKey=b'k'*32)
    assert client.list_multipart_uploads(Bucket='test-bucket').get('Uploads',[])==[]
    error('InvalidStorageClass',client.put_object,Bucket='test-bucket',Key='unsupported',Body=b'data',StorageClass='GLACIER')


def test_copy_conditions_and_unversioned_store(client):
    tag=client.put_object(Bucket='test-bucket',Key='source',Body=b'current')['ETag']
    error('PreconditionFailed',client.copy_object,Bucket='test-bucket',Key='copy',CopySource={'Bucket':'test-bucket','Key':'source'},CopySourceIfNoneMatch=tag)
    error('NoSuchVersion',client.get_object,Bucket='test-bucket',Key='source',VersionId='not-a-version')
    error('NoSuchVersion',client.delete_object,Bucket='test-bucket',Key='source',VersionId='not-a-version')
    assert client.get_object(Bucket='test-bucket',Key='source',VersionId='null')['Body'].read()==b'current'


def test_browser_sessions_and_logout(server, client):
    gateway = server.url + '/_ui/s3/'
    headers = {'X-Pocket-Request': '1'}
    credentials = {'access': ACCESS, 'secret': SECRET}
    for kwargs in ({}, {'auth': (ACCESS, SECRET)}, {'cookies': {'pocket_session': 'forged'}}):
        r = requests.get(gateway, **kwargs)
        assert r.status_code == 401 and 'WWW-Authenticate' not in r.headers
        assert r.headers['Cache-Control'] == 'no-store'
    login = server.url + '/_ui/login'
    assert requests.post(login, json=credentials).status_code == 403
    assert requests.post(login, json=credentials, headers={**headers, 'Sec-Fetch-Site': 'cross-site'}).status_code == 403
    assert requests.post(login, json={**credentials, 'secret': 'wrong'}, headers=headers).status_code == 401
    assert requests.post(login, data='bad', headers=headers).status_code == 415
    assert requests.post(login, data='bad', headers={**headers, 'Content-Type': 'application/json'}).status_code == 400
    assert requests.post(login, json={'secret': 'x' * 17000}, headers=headers).status_code == 413
    session = server.login()
    token = session.cookies.get('pocket_session')
    assert session.get(gateway).status_code == 200
    assert session.get(server.url + '/_ui/session').status_code == 204
    assert session.get(server.url).status_code == 403  # Cookies never authorize the S3 API.
    assert session.get(server.url + '/_ui/logout').status_code == 405
    assert session.post(server.url + '/_ui/logout').status_code == 403
    second = server.login()
    r = session.post(server.url + '/_ui/logout', headers=headers)
    assert r.status_code == 204 and 'Max-Age=0' in r.headers['Set-Cookie']
    assert session.get(gateway).status_code == 401
    assert requests.get(gateway, cookies={'pocket_session': token}).status_code == 401
    assert second.get(gateway).status_code == 200
    # Logging in again rotates the current session instead of retaining it.
    old = second.cookies.get('pocket_session')
    r = second.post(login, json=credentials, headers=headers)
    cookie = r.headers['Set-Cookie']
    assert all(flag in cookie for flag in ['HttpOnly', 'SameSite=Strict', 'Path=/_ui', 'Max-Age=43200'])
    assert requests.get(gateway, cookies={'pocket_session': old}).status_code == 401
    server.stop()
    server.start()
    assert second.get(gateway).status_code == 401


def test_secure_session_cookie(server):
    server.stop()
    server.env['POCKET_COOKIE_SECURE'] = 'true'
    server.start()
    r = requests.post(server.url + '/_ui/login', json={'access': ACCESS, 'secret': SECRET},
                      headers={'X-Pocket-Request': '1'})
    assert r.status_code == 204 and '; Secure' in r.headers['Set-Cookie']
