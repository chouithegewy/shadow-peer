import os
import hashlib

def main():
    piece_size = 1024
    piece_0 = bytes([1]) * piece_size
    piece_1 = bytes([2]) * piece_size
    
    video_data = piece_0 + piece_1
    
    # Calculate SHA-1
    h0 = hashlib.sha1(piece_0).hexdigest()
    h1 = hashlib.sha1(piece_1).hexdigest()
    
    print(f"Piece 0 SHA-1: {h0}")
    print(f"Piece 1 SHA-1: {h1}")
    print(f"Total size: {len(video_data)} bytes")
    
    output_path = os.path.join(os.path.dirname(__file__), 'mock_video.mp4')
    with open(output_path, 'wb') as f:
        f.write(video_data)
    print(f"Wrote mock video to {output_path}")

if __name__ == '__main__':
    main()
